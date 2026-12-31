use crate::{
    engine::dns_pool::EdgeDnsPool,
    engine::oss_protocol::{
        complete_meta, oss_url, put_meta_with_ctx, validate_std_upload_url, xml, OSS_USER_AGENT,
    },
    engine::sha1_state::{Sha1State, StdSha1Ctx},
    manager::{
        cancellable, check, err, io_err, net_err, now, Result, RunTelemetry, TransferManager,
    },
};
use super::{LiveProgress, UploadDirBaselineEntry, UPLOAD_BASELINE_CACHE_TTL};
use base64::{engine::general_purpose::STANDARD, Engine};
use md5::{Digest, Md5};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{fs, task::JoinSet};
use tokio_util::sync::CancellationToken;
const INSPECT_BUF_CAP: usize = 2 * 1024 * 1024;
const STREAM_CHUNK_BYTES: usize = 256 * 1024;
const OBSERVED_PART_BYTES: u64 = 4 * 1024 * 1024;
const STD_SINGLE_PART_MAX_BYTES: u64 = 4 * 1024 * 1024;
const STD_GET_UPLOAD_URLS_BATCH: usize = 50;
const DEFER_INSPECT_MIN_BYTES: u64 = 64 * 1024 * 1024;
const DESTINATION_PAGE_SIZE: i64 = 100;
const LARGE_DESTINATION_PAGE_SIZE: i64 = 1000;
/// Anti-bloat default concurrency: 100 Mbps uplink benchmarks peak at c=3 (9.77-11.24 MiB/s),
/// whereas c=6 collapses -67% due to bufferbloat and OSS throttling.
const DEFAULT_SAFE_UPLOAD_CONCURRENCY: usize = 3;
/// Empirical OSS safety ceiling: only explicit high-concurrency overrides or proven high-uplink
/// adaptive promotion (> 15 MiB/s with 0 retries) may scale into 4..=6.
const MAX_SAFE_UPLOAD_CONCURRENCY: usize = 6;
/// Minimum clean batch throughput required to adaptively promote concurrency above c=3.
const HIGH_UPLINK_PROMOTE_BPS: f64 = 15.0 * 1024.0 * 1024.0;
/// OSS permits ±15 min clock skew; discard prefetched auths at 10 min so every PUT has >=5 min headroom.
const PREFETCH_AUTH_MAX_AGE: Duration = Duration::from_secs(600);
/// Cap concurrent `/file/upload/auth` RPCs in the lookahead prefetcher to avoid API bursts.
const PREFETCH_AUTH_MAX_INFLIGHT: usize = 3;
const EMPTY_FILE_SHA1: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
const EMPTY_FILE_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";
const STD_FALLBACK_RETRY_CODE: &str = "STD_FALLBACK_LEGACY_RETRY";
#[derive(Clone, Default, Serialize, Deserialize)]
struct Checkpoint {
    #[serde(default)]
    size: u64,
    #[serde(default)]
    modified: u128,
    #[serde(default)]
    md5: String,
    #[serde(default)]
    sha1: String,
    #[serde(default)]
    baseline: Option<Vec<Value>>,
    #[serde(default)]
    pre: Option<Value>,
    #[serde(default)]
    part_size: u64,
    #[serde(default)]
    parts: BTreeMap<u64, String>,
    #[serde(default)]
    phase: String,
    #[serde(default)]
    identity: Option<String>,
    #[serde(default)]
    parallel_requested: bool,
    #[serde(default)]
    parallel_disabled: bool,
    #[serde(default)]
    part_thread: u64,
    #[serde(default)]
    returned_fid: Option<String>,
    #[serde(default)]
    std_mode: bool,
    #[serde(default)]
    std_disabled: bool,
    #[serde(default)]
    legacy_part_size: u64,
}
const SMALL_CHECKPOINT_DISK_SKIP_BYTES: u64 = 4 * 1024 * 1024;

/// Mutating or commit-sensitive phases must always be durably checkpointed to disk
/// regardless of file size so crash recovery preserves `COMMIT_UNCERTAIN` safety (G13).
fn is_durable_checkpoint_phase(phase: &str) -> bool {
    matches!(
        phase,
        "pre_started"
            | "pre_prepared"
            | "prepared"
            | "hash_started"
            | "parts"
            | "complete_started"
            | "completed"
            | "finish_started"
            | "result"
    )
}

fn should_write_checkpoint_sidecar(cp: &Checkpoint) -> bool {
    cp.size >= SMALL_CHECKPOINT_DISK_SKIP_BYTES
        || cp.parts.len() > 1
        || cp.pre.is_some()
        || cp.std_disabled
        || is_durable_checkpoint_phase(&cp.phase)
}

fn store_timed(
    m: &TransferManager,
    id: &str,
    cp: &Checkpoint,
    tel: Option<&RunTelemetry>,
) -> Result<()> {
    let started = Instant::now();
    let value = serde_json::to_value(cp).map_err(|_| err("LOCAL_IO", "上传进度序列化失败"))?;
    let res = if should_write_checkpoint_sidecar(cp) {
        m.checkpoint(id, value)
    } else {
        m.checkpoint_in_memory(id, value)
    };
    if let Some(tel) = tel {
        tel.add_upload_checkpoint_time(started.elapsed());
    }
    res
}
fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| err("SERVER", format!("上传信息缺少 {key}")))
}
#[derive(Clone, Eq)]
struct FileStamp {
    size: u64,
    modified: u128,
    identity: Option<String>,
    created_ms: Option<u64>,
}
impl PartialEq for FileStamp {
    fn eq(&self, other: &Self) -> bool {
        self.size == other.size && self.modified == other.modified && self.identity == other.identity
    }
}
impl FileStamp {
    fn from(metadata: &std::fs::Metadata) -> Result<Self> {
        if !metadata.is_file() {
            return Err(err("UPLOAD_SOURCE_TYPE", "请选择普通文件上传，此路径不是普通文件"));
        }
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            Some(format!("{}:{}", metadata.dev(), metadata.ino()))
        };
        #[cfg(not(unix))]
        let identity = None;
        let created_ms = metadata
            .created()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .filter(|&ms| ms > 0);
        Ok(Self {
            size: metadata.len(),
            modified: metadata
                .modified()
                .map_err(io_err)?
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos(),
            identity,
            created_ms,
        })
    }

    fn updated_at_ms(&self) -> u64 {
        let ms = (self.modified / 1_000_000) as u64;
        if ms > 0 {
            ms
        } else {
            now()
        }
    }

    fn created_at_ms(&self) -> u64 {
        self.created_ms
            .filter(|&ms| ms > 0)
            .unwrap_or_else(|| self.updated_at_ms())
    }
}
type Sha1InspectOutput = (String, BTreeMap<u64, String>, BTreeMap<u64, StdSha1Ctx>);

struct Inspection {
    md5: String,
    sha1: String,
    contexts: BTreeMap<u64, String>,
    std_contexts: BTreeMap<u64, StdSha1Ctx>,
    part_md5: BTreeMap<u64, String>,
}

const MIN_PART_SIZE_BYTES: u64 = 64 * 1024;
const MAX_PART_SIZE_BYTES: u64 = 256 * 1024 * 1024;

fn validate_part_size(size: u64) -> Result<u64> {
    if !(MIN_PART_SIZE_BYTES..=MAX_PART_SIZE_BYTES).contains(&size) || !size.is_multiple_of(64) {
        return Err(err(
            "SERVER",
            format!(
                "服务端分片大小不合法（{size} 字节），必须为 64 字节对齐且介于 64 KiB 与 256 MiB 之间"
            ),
        ));
    }
    Ok(size)
}

async fn inspect(
    path: &Path,
    expected: &FileStamp,
    part_size: Option<u64>,
    token: &CancellationToken,
) -> Result<Inspection> {
    let path_buf = path.to_path_buf();
    let expected = expected.clone();
    let tok = token.clone();
    tokio::task::spawn_blocking(move || -> Result<Inspection> {
        use std::io::Read;
        let mut file = std::fs::File::open(super::download::fs_path(&path_buf)).map_err(io_err)?;
        if FileStamp::from(&file.metadata().map_err(io_err)?)? != expected {
            return Err(err("CONFLICT", "本地文件已被替换，已停止上传"));
        }
        // A single part uses the full digest and has no prefix state to export.
        let boundaries = part_size.filter(|&span| expected.size > span);
        let expected_size = expected.size;
        let buffer_size = expected_size.clamp(1, INSPECT_BUF_CAP as u64) as usize;

        let (md5_out, sha1_out, read_res) = std::thread::scope(|scope| {
            let (tx_md5, rx_md5) = std::sync::mpsc::sync_channel::<Arc<[u8]>>(4);
            let (tx_sha1, rx_sha1) = std::sync::mpsc::sync_channel::<Arc<[u8]>>(4);

            // Thread 1: full MD5 + per-part MD5 digests.
            let md5_handle = scope.spawn(move || -> Result<(String, BTreeMap<u64, String>)> {
                let mut md5 = Md5::new();
                let mut part_md5 = Md5::new();
                let mut part_md5_map = BTreeMap::new();
                let mut pos = 0u64;
                for chunk in rx_md5 {
                    md5.update(&chunk);
                    if let Some(span) = boundaries {
                        part_md5.update(&chunk);
                        pos += chunk.len() as u64;
                        if pos.is_multiple_of(span) || pos == expected_size {
                            part_md5_map.insert(
                                (pos - 1) / span + 1,
                                format!("{:x}", part_md5.finalize_reset()),
                            );
                        }
                    } else {
                        pos += chunk.len() as u64;
                    }
                }
                let full_md5 = format!("{:x}", md5.finalize());
                Ok((full_md5, part_md5_map))
            });

            // Thread 2: hardware-accelerated SHA-1 (Sha1State for multipart prefix exports,
            // ring::digest SHA-1 for single-part files).
            let sha1_handle = scope.spawn(move || -> Result<Sha1InspectOutput> {
                    let mut sha1_only = if boundaries.is_none() {
                        Some(ring::digest::Context::new(
                            &ring::digest::SHA1_FOR_LEGACY_USE_ONLY,
                        ))
                    } else {
                        None
                    };
                    let mut prefix = if boundaries.is_some() {
                        Some(Sha1State::new())
                    } else {
                        None
                    };
                    let mut contexts = BTreeMap::new();
                    let mut std_contexts = BTreeMap::new();
                    let mut pos = 0u64;
                    for chunk in rx_sha1 {
                        if let (Some(span), Some(pref)) = (boundaries, prefix.as_ref()) {
                            if pos > 0 && pos < expected_size && pos.is_multiple_of(span) {
                                let part_no = pos / span + 1;
                                contexts.insert(part_no, pref.export_base64()?);
                                std_contexts.insert(part_no, pref.export_std_ctx()?);
                            }
                        }
                        if let Some(ref mut s) = sha1_only {
                            s.update(&chunk);
                        }
                        if let Some(ref mut pref) = prefix {
                            pref.update(&chunk)?;
                        }
                        pos += chunk.len() as u64;
                    }
                    let sha1 = if let Some(pref) = prefix {
                        pref.finalize_hex()?
                    } else {
                        hex::encode(sha1_only.unwrap().finish().as_ref())
                    };
                    Ok((sha1, contexts, std_contexts))
                },
            );

            // Reader thread: stream file chunks aligned to part boundaries into both hashers.
            let read_res: Result<u64> = (|| {
                let mut buffer = vec![0u8; buffer_size];
                let mut position = 0u64;
                loop {
                    check(&tok)?;
                    let max = boundaries
                        .map(|span| (span - position % span).min(buffer.len() as u64) as usize)
                        .unwrap_or(buffer.len());
                    let count = file.read(&mut buffer[..max]).map_err(io_err)?;
                    if count == 0 {
                        break;
                    }
                    let next_position = position + count as u64;
                    if next_position > expected_size {
                        return Err(err("CONFLICT", "上传文件读取期间增长，已停止提交"));
                    }
                    let chunk: Arc<[u8]> = Arc::from(&buffer[..count]);
                    if tx_md5.send(chunk.clone()).is_err() || tx_sha1.send(chunk).is_err() {
                        break;
                    }
                    position = next_position;
                }
                Ok(position)
            })();
            drop(tx_md5);
            drop(tx_sha1);

            let md5_out = md5_handle
                .join()
                .unwrap_or_else(|_| Err(err("LOCAL_IO", "校验上传源文件 MD5 线程异常")));
            let sha1_out = sha1_handle
                .join()
                .unwrap_or_else(|_| Err(err("LOCAL_IO", "校验上传源文件 SHA1 线程异常")));
            (md5_out, sha1_out, read_res)
        });

        let position = read_res?;
        let (md5_hex, mut part_md5) = md5_out?;
        let (sha1_hex, contexts, std_contexts) = sha1_out?;

        if position != expected.size {
            return Err(err("CONTENT_MISMATCH", "上传源文件读取长度不符"));
        }
        if FileStamp::from(&std::fs::metadata(&path_buf).map_err(io_err)?)? != expected {
            return Err(err("CONFLICT", "本地文件在上传期间发生变化，已停止提交"));
        }
        if part_size.is_some() && boundaries.is_none() && expected.size != 0 {
            part_md5.insert(1, md5_hex.clone());
        }
        Ok(Inspection {
            md5: md5_hex,
            sha1: sha1_hex,
            contexts,
            std_contexts,
            part_md5,
        })
    })
    .await
    .map_err(|_| err("LOCAL_IO", "校验上传源文件失败"))?
}
async fn signature(
    m: &TransferManager,
    pre: &Value,
    meta: String,
    token: &CancellationToken,
    generation: u64,
) -> Result<String> {
    let env=cancellable(token,m.inner.core.post_in_session(generation,"/1/clouddrive/file/upload/auth",json!({"task_id":required(pre,"task_id")?,"auth_info":pre["auth_info"],"auth_meta":meta}))).await?;
    required(&env["data"], "auth_key").map(str::to_string)
}
fn retryable_upload_status(status: u16) -> bool {
    matches!(status, 408 | 425 | 429 | 500..=599)
}

fn is_transient_recovery_error(e: &quark_core::Error) -> bool {
    e.code == "NETWORK" || e.http_status.is_some_and(|s| matches!(s, 502..=504))
}

fn parse_oss_error_code(text: &str) -> Option<String> {
    text.split_once("<Code>")
        .and_then(|(_, s)| s.split_once("</Code>"))
        .map(|(s, _)| s)
        .filter(|s| !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(str::to_owned)
}

fn is_upload_session_reset_biz(biz: Option<i64>) -> bool {
    matches!(biz, Some(43001 | 43005 | 43006 | 43008))
}

fn is_upload_session_reset_error(e: &quark_core::Error) -> bool {
    is_upload_session_reset_biz(e.biz_code)
        || e.http_status == Some(404)
        || e.code == "NO_SUCH_UPLOAD"
}

fn is_complete_session_reset_error(e: &quark_core::Error) -> bool {
    is_upload_session_reset_error(e) || e.code == "NOT_FOUND"
}

/// Resolve the cloud filename to upload under: prefer `task.cloud_name` (disambiguated/sanitized
/// by `upload_plan` for conflicts, illegal characters, or overlong names), falling back to the
/// local file's basename when unset or empty.
fn resolve_upload_cloud_name<'a>(
    cloud_name: Option<&'a str>,
    local: &'a Path,
) -> Result<&'a str> {
    cloud_name
        .filter(|s| !s.is_empty())
        .or_else(|| {
            local
                .file_name()
                .and_then(|s| s.to_str())
                .filter(|s| !s.is_empty())
        })
        .ok_or_else(|| err("UPLOAD_SOURCE_NAME", "上传文件名不可用，请更名后重新选择"))
}

fn reset_dead_upload_session(cp: &mut Checkpoint) {
    cp.pre = None;
    cp.parts.clear();
    cp.phase.clear();
    cp.returned_fid = None;
    cp.std_mode = false;
    cp.part_size = 0;
    cp.legacy_part_size = 0;
}

fn finalize_dead_upload_session(
    m: &TransferManager,
    id: &str,
    cp: &mut Checkpoint,
    allow_std_legacy_fallback: bool,
    original_err: quark_core::Error,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    let fallback_legacy = allow_std_legacy_fallback
        && cp.std_mode
        && !cp.std_disabled
        && matches!(original_err.biz_code, Some(43001 | 43006 | 43008));
    reset_dead_upload_session(cp);
    if fallback_legacy {
        cp.std_disabled = true;
    }
    store_timed(m, id, cp, Some(tel))?;
    if fallback_legacy {
        Err(err(
            STD_FALLBACK_RETRY_CODE,
            "标准上传提交返回服务端状态异常，自动切换传统通道重试",
        ))
    } else {
        Err(original_err)
    }
}

#[derive(Debug)]
enum DeadSessionConfirmOutcome {
    Present(String),
    Absent,
    Uncertain(quark_core::Error),
}

fn has_unconfirmed_new_same_name_item(files: &[Value], checkpoint: &Checkpoint) -> bool {
    let baseline = checkpoint.baseline.as_deref().unwrap_or(&[]);
    files.iter().any(|item| {
        if item.get("dir").and_then(Value::as_bool) == Some(true)
            || item.get("file").and_then(Value::as_bool) == Some(false)
        {
            return false;
        }
        let is_unchanged_baseline = baseline.iter().any(|old| {
            old["fid"] == item["fid"]
                && old["size"] == item["size"]
                && item["updatedAt"].as_u64().unwrap_or(0)
                    <= old["updatedAt"].as_u64().unwrap_or(0)
        });
        !is_unchanged_baseline
    })
}

fn classify_dead_session_folder_items(
    files: &[Value],
    parent: &str,
    cp: &Checkpoint,
    info_uncertain_err: Option<quark_core::Error>,
    saw_unverified_info_candidate: bool,
) -> DeadSessionConfirmOutcome {
    let changed = select_changed_items_in_parent(files, Some(parent), cp);
    if changed.len() == 1 {
        return match verified_result(changed[0], cp, true) {
            Ok(true) => match changed[0]["fid"].as_str().filter(|s| !s.is_empty()) {
                Some(fid) => DeadSessionConfirmOutcome::Present(fid.to_string()),
                None => DeadSessionConfirmOutcome::Uncertain(err("TASK_FAILED", "上传结果缺少fid")),
            },
            Ok(false) => DeadSessionConfirmOutcome::Uncertain(err(
                "COMMIT_UNCERTAIN",
                "目标目录已出现同名同大小文件，但缺少摘要无法确认归属，已保留上传进度",
            )),
            Err(e) => DeadSessionConfirmOutcome::Uncertain(e),
        };
    }
    if changed.len() > 1 {
        return DeadSessionConfirmOutcome::Uncertain(err(
            "CONFLICT",
            "出现多个同名上传结果，请核对归属",
        ));
    }
    if has_unconfirmed_new_same_name_item(files, cp) {
        return DeadSessionConfirmOutcome::Uncertain(err(
            "COMMIT_UNCERTAIN",
            "目标目录已出现同名新文件，暂时无法确认是否已落盘，已保留上传进度",
        ));
    }
    if saw_unverified_info_candidate {
        return DeadSessionConfirmOutcome::Uncertain(err(
            "COMMIT_UNCERTAIN",
            "服务端返回了待确认的文件记录，暂时无法确认是否已落盘，已保留上传进度",
        ));
    }
    if let Some(info_err) = info_uncertain_err {
        return DeadSessionConfirmOutcome::Uncertain(info_err);
    }
    DeadSessionConfirmOutcome::Absent
}

#[allow(clippy::too_many_arguments)]
async fn confirm_dead_upload_session(
    m: &TransferManager,
    parent: &str,
    name: &str,
    cp: &Checkpoint,
    timeout: Duration,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> DeadSessionConfirmOutcome {
    let pub_started = Instant::now();
    let outcome = async {
        if let Err(e) = check(token) {
            return DeadSessionConfirmOutcome::Uncertain(e);
        }
        if let Err(e) = m.inner.core.ensure_session(generation) {
            return DeadSessionConfirmOutcome::Uncertain(e);
        }
        let deadline = tokio::time::Instant::now() + timeout;
        let mut info_uncertain_err: Option<quark_core::Error> = None;
        let mut saw_unverified_info_candidate = false;

        if let Some(fid) = cp.returned_fid.as_deref().filter(|s| !s.is_empty()) {
            let info_res = match tokio::time::timeout_at(
                deadline,
                cancellable(
                    token,
                    m.inner.core.call(
                        "fs.info",
                        json!({ "fid": fid, "_expectedSessionGeneration": generation }),
                    ),
                ),
            )
            .await
            {
                Ok(res) => res,
                Err(_) => {
                    return DeadSessionConfirmOutcome::Uncertain(err(
                        "TIMEOUT",
                        "确认上传结果超时；已保留进度",
                    ));
                }
            };
            if let Err(e) = m.inner.core.ensure_session(generation) {
                return DeadSessionConfirmOutcome::Uncertain(e);
            }
            match info_res {
                Ok(item) => {
                    if matches_upload_candidate(&item, Some(parent), cp) {
                        match verified_result(&item, cp, true) {
                            Ok(true) => {
                                return DeadSessionConfirmOutcome::Present(fid.to_string());
                            }
                            Ok(false) => {
                                saw_unverified_info_candidate = true;
                            }
                            Err(e) => return DeadSessionConfirmOutcome::Uncertain(e),
                        }
                    } else if item.get("fid").and_then(Value::as_str) == Some(fid) {
                        saw_unverified_info_candidate = true;
                    }
                }
                Err(e)
                    if matches!(
                        e.code.as_str(),
                        "ABORTED" | "NEED_LOGIN" | "ACCOUNT_MISMATCH"
                    ) =>
                {
                    return DeadSessionConfirmOutcome::Uncertain(e);
                }
                Err(e) if e.code == "NOT_FOUND" || e.http_status == Some(404) => {}
                Err(e) => {
                    info_uncertain_err = Some(e);
                }
            }
        }

        if let Err(e) = check(token) {
            return DeadSessionConfirmOutcome::Uncertain(e);
        }
        let files = match tokio::time::timeout_at(
            deadline,
            matching(m, parent, name, token, generation),
        )
        .await
        {
            Ok(Ok(files)) => files,
            Ok(Err(e)) => return DeadSessionConfirmOutcome::Uncertain(e),
            Err(_) => {
                return DeadSessionConfirmOutcome::Uncertain(err(
                    "TIMEOUT",
                    "确认上传结果超时；已保留进度",
                ));
            }
        };
        classify_dead_session_folder_items(
            &files,
            parent,
            cp,
            info_uncertain_err,
            saw_unverified_info_candidate,
        )
    }
    .await;
    tel.add_publish_ms(pub_started.elapsed().as_millis() as u64);
    outcome
}

#[allow(clippy::too_many_arguments)]
fn apply_dead_upload_session_outcome(
    m: &TransferManager,
    id: &str,
    cp: &mut Checkpoint,
    allow_std_legacy_fallback: bool,
    original_err: quark_core::Error,
    outcome: DeadSessionConfirmOutcome,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    match outcome {
        DeadSessionConfirmOutcome::Present(fid) => {
            m.update(id, |t| t.fid = Some(fid), false)?;
            cp.phase = "result".into();
            store_timed(m, id, cp, Some(tel))?;
            m.progress_with_telemetry(id, cp.size, cp.size, Some(tel))
        }
        DeadSessionConfirmOutcome::Absent => {
            check(token)?;
            finalize_dead_upload_session(m, id, cp, allow_std_legacy_fallback, original_err, tel)
        }
        DeadSessionConfirmOutcome::Uncertain(confirm_err) => Err(confirm_err),
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_dead_upload_session(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    cp: &mut Checkpoint,
    allow_std_legacy_fallback: bool,
    original_err: quark_core::Error,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    let outcome = confirm_dead_upload_session(
        m,
        parent,
        name,
        cp,
        Duration::from_secs(4),
        token,
        generation,
        tel,
    )
    .await;
    apply_dead_upload_session_outcome(
        m,
        id,
        cp,
        allow_std_legacy_fallback,
        original_err,
        outcome,
        token,
        tel,
    )
}

#[allow(clippy::too_many_arguments)]
async fn finish_confirm_published(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    checkpoint: &Checkpoint,
    require_digest: bool,
    timeout: Duration,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    let pub_started = Instant::now();
    let res = confirm_with_timeout(
        m,
        id,
        parent,
        name,
        checkpoint,
        require_digest,
        timeout,
        token,
        generation,
    )
    .await;
    tel.add_publish_ms(pub_started.elapsed().as_millis() as u64);
    res
}

#[allow(clippy::too_many_arguments)]
async fn finish_api_and_confirm(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    cp: &mut Checkpoint,
    key: &str,
    task_id: &str,
    fallback_phase: &str,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    tel.set_stage("finish_api");
    check(token)?;
    m.inner.core.ensure_session(generation)?;
    cp.phase = "finish_started".into();
    store_timed(m, id, cp, Some(tel))?;
    let pub_started = Instant::now();
    let finish_res = m
        .inner
        .core
        .post_in_session(
            generation,
            "/1/clouddrive/file/upload/finish",
            json!({ "obj_key": key, "task_id": task_id }),
        )
        .await;
    tel.add_publish_ms(pub_started.elapsed().as_millis() as u64);
    match finish_res {
        Ok(env) => {
            if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                cp.returned_fid = Some(fid.to_string());
            }
        }
        Err(e) => {
            if is_upload_session_reset_error(&e) {
                return handle_dead_upload_session(
                    m,
                    id,
                    parent,
                    name,
                    cp,
                    false,
                    e,
                    token,
                    generation,
                    tel,
                )
                .await;
            }
            if is_definitive_rejection(&e) {
                cp.phase = fallback_phase.into();
                store_timed(m, id, cp, Some(tel))?;
            }
            return Err(e);
        }
    }
    cp.phase = "result".into();
    store_timed(m, id, cp, Some(tel))?;
    tel.set_stage("confirm");
    m.progress_with_telemetry(id, cp.size, cp.size, Some(tel))?;
    finish_confirm_published(
        m,
        id,
        parent,
        name,
        cp,
        false,
        Duration::from_secs(30),
        token,
        generation,
        tel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
fn build_std_single_pre_body(
    sha1: &str,
    md5: &str,
    parent: &str,
    size: u64,
    name: &str,
    mime: &str,
    created_at: u64,
    updated_at: u64,
) -> Value {
    json!({
        "pds_version": "std",
        "header_ver": "std",
        "upload_type": "single_part",
        "sha1": sha1,
        "md5": md5,
        "pdir_fid": parent,
        "dir_name": "",
        "size": size,
        "file_name": name,
        "format_type": mime,
        "parallel_upload": true,
        "l_created_at": created_at,
        "l_updated_at": updated_at,
        "part_info_list": [
            {
                "content_type": "application/json",
                "part_number": 1,
                "part_size": size
            }
        ]
    })
}

#[allow(clippy::too_many_arguments)]
fn build_std_multi_pre_body(
    parent: &str,
    size: u64,
    name: &str,
    mime: &str,
    parallel_upload: bool,
    created_at: u64,
    updated_at: u64,
) -> Value {
    json!({
        "pds_version": "std",
        "header_ver": "std",
        "upload_type": "multi_part",
        "ccp_hash_update": true,
        "parallel_upload": parallel_upload,
        "dir_name": "",
        "file_name": name,
        "format_type": mime,
        "l_created_at": created_at,
        "l_updated_at": updated_at,
        "pdir_fid": parent,
        "size": size
    })
}

#[allow(clippy::too_many_arguments)]
fn build_legacy_pre_body(
    parent: &str,
    size: u64,
    name: &str,
    mime: &str,
    parallel_upload: bool,
    created_at: u64,
    updated_at: u64,
) -> Value {
    let mut body = json!({
        "ccp_hash_update": true,
        "parallel_upload": parallel_upload,
        "dir_name": "",
        "file_name": name,
        "format_type": mime,
        "l_created_at": created_at,
        "l_updated_at": updated_at,
        "pdir_fid": parent,
        "size": size
    });
    if size == 0 {
        body["sha1"] = json!(EMPTY_FILE_SHA1);
        body["md5"] = json!(EMPTY_FILE_MD5);
    }
    body
}

fn build_std_get_upload_urls_body(
    task_id: &str,
    upload_id: &str,
    parts: &[(u64, u64)],
    std_contexts: &BTreeMap<u64, StdSha1Ctx>,
    with_context: bool,
) -> Value {
    let part_info_list: Vec<Value> = parts
        .iter()
        .take(STD_GET_UPLOAD_URLS_BATCH)
        .map(|&(pno, sz)| {
            let mut item = json!({
                "content_type": "application/json",
                "part_number": pno,
                "part_size": sz,
            });
            if with_context && pno > 1 {
                if let Some(ctx) = std_contexts.get(&pno) {
                    if let Ok(ctx_val) = serde_json::to_value(ctx) {
                        item["parallel_sha1_ctx"] = ctx_val;
                    }
                }
            }
            item
        })
        .collect();
    json!({
        "header_ver": "std",
        "task_id": task_id,
        "upload_id": upload_id,
        "part_info_list": part_info_list,
    })
}

fn build_std_finish_body(task_id: &str, parts: &BTreeMap<u64, String>) -> Value {
    let part_info_list: Vec<Value> = parts
        .iter()
        .map(|(&part_number, etag)| {
            let clean = etag.trim_matches('"');
            json!({
                "etag": format!("\"{clean}\""),
                "part_number": part_number,
            })
        })
        .collect();
    json!({
        "task_id": task_id,
        "pds_version": "std",
        "part_info_list": part_info_list,
    })
}

fn resumed_std_single_part(
    cp: &Checkpoint,
    pre: &Value,
    size: u64,
) -> Option<(StdSignedPart, Option<String>)> {
    if !cp.std_mode || size > STD_SINGLE_PART_MAX_BYTES {
        return None;
    }
    let signed = parse_std_single_signed_part(pre)?;
    let upload_id = pre["upload_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Some((signed, upload_id))
}

fn reset_expired_std_single_checkpoint(cp: &mut Checkpoint) -> bool {
    if !cp.parts.is_empty() {
        return false;
    }
    cp.pre = None;
    cp.std_mode = false;
    cp.phase.clear();
    true
}

fn resolve_legacy_fallback_part_size(cp: &Checkpoint, pre: &Value) -> u64 {
    if cp.legacy_part_size > 0 && validate_part_size(cp.legacy_part_size).is_ok() {
        return cp.legacy_part_size;
    }
    pre["part_size"]
        .as_u64()
        .filter(|&v| validate_part_size(v).is_ok())
        .unwrap_or(OBSERVED_PART_BYTES)
}

fn choose_std_part_size(size: u64, server_part_size: u64) -> u64 {
    if server_part_size == OBSERVED_PART_BYTES && size >= 32 * 1024 * 1024 {
        let preferred = if size >= 256 * 1024 * 1024 {
            16 * 1024 * 1024
        } else {
            8 * 1024 * 1024
        };
        if validate_part_size(preferred).is_ok() && size.div_ceil(preferred) <= 10_000 {
            return preferred;
        }
    }
    server_part_size
}

fn is_skipped_std_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host" | "content-length" | "authorization" | "content-type" | "cookie"
    )
}

fn extract_std_common_headers(headers_val: &Value) -> Vec<(String, String)> {
    let Some(map) = headers_val.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(map.len());
    for (k, v) in map {
        if is_skipped_std_header(k) {
            continue;
        }
        if let Some(val) = v.as_str().filter(|s| !s.is_empty()) {
            out.push((k.clone(), val.to_string()));
        }
    }
    out
}

fn merge_std_headers(common: &Value, per_part: &Value) -> Vec<(String, String)> {
    let mut out = extract_std_common_headers(common);
    let extra = extract_std_common_headers(per_part);
    for (k, v) in extra {
        if let Some(slot) = out.iter_mut().find(|(ek, _)| ek.eq_ignore_ascii_case(&k)) {
            slot.1 = v;
        } else {
            out.push((k, v));
        }
    }
    out
}

#[derive(Clone, Debug)]
struct StdSignedPart {
    raw_url: String,
    signature: String,
    headers: Vec<(String, String)>,
}

fn parse_std_signed_part_entry(data: &Value, entry: &Value) -> Option<StdSignedPart> {
    let raw_url = entry["upload_url"]
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_string();
    let signature = entry["signature_info"]["signature"]
        .as_str()
        .filter(|s| !s.is_empty())?
        .to_string();
    let headers = merge_std_headers(&data["headers"], &entry["headers"]);
    Some(StdSignedPart {
        raw_url,
        signature,
        headers,
    })
}

fn parse_std_single_signed_part(data: &Value) -> Option<StdSignedPart> {
    for key in ["part_info_list", "upload_urls"] {
        if let Some(list) = data.get(key).and_then(Value::as_array) {
            if let Some(parsed) = list
                .iter()
                .find_map(|entry| parse_std_signed_part_entry(data, entry))
            {
                return Some(parsed);
            }
        }
    }
    None
}

fn parse_std_batch_signed_parts_list(
    data: &Value,
    list: &[Value],
    requested: &[(u64, u64)],
) -> Result<HashMap<u64, StdSignedPart>> {
    let mut out = HashMap::with_capacity(requested.len());
    for (idx, entry) in list.iter().enumerate() {
        let pno = entry["part_number"]
            .as_u64()
            .or_else(|| requested.get(idx).map(|(n, _)| *n))
            .ok_or_else(|| err("SERVER", "标准上传签名缺少 part_number"))?;
        let raw_url = entry["upload_url"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("SERVER", "标准上传签名缺少 upload_url"))?
            .to_string();
        let signature = entry["signature_info"]["signature"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| err("SERVER", "标准上传签名缺少 signature"))?
            .to_string();
        let headers = merge_std_headers(&data["headers"], &entry["headers"]);
        out.insert(
            pno,
            StdSignedPart {
                raw_url,
                signature,
                headers,
            },
        );
    }
    for &(pno, _) in requested {
        if !out.contains_key(&pno) {
            return Err(err(
                "SERVER",
                format!("标准上传签名缺少分片 {pno} 的上传地址"),
            ));
        }
    }
    Ok(out)
}

fn parse_std_batch_signed_parts(
    data: &Value,
    requested: &[(u64, u64)],
) -> Result<HashMap<u64, StdSignedPart>> {
    let mut first_err: Option<quark_core::Error> = None;
    for key in ["upload_urls", "part_info_list"] {
        if let Some(list) = data.get(key).and_then(Value::as_array) {
            match parse_std_batch_signed_parts_list(data, list, requested) {
                Ok(parsed) => return Ok(parsed),
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    }
    Err(first_err.unwrap_or_else(|| err("SERVER", "标准上传签名响应缺少 upload_urls")))
}

fn has_legacy_oss_fields(data: &Value) -> bool {
    ["task_id", "bucket", "obj_key", "upload_url", "upload_id"]
        .iter()
        .all(|k| data[*k].as_str().is_some_and(|s| !s.is_empty()))
}

fn is_std_fallback_rejection(e: &quark_core::Error) -> bool {
    is_definitive_rejection(e)
        && !matches!(
            e.code.as_str(),
            "NEED_LOGIN"
                | "NO_SPACE"
                | "QUOTA_EXCEEDED"
                | "FORBIDDEN"
                | "RATE_LIMIT"
                | "CONFLICT"
                | "NAME_CONFLICT"
                | "ABORTED"
                | "SECRET_LOCKED"
                | "SECRET_NOT_SET"
        )
}

#[allow(clippy::too_many_arguments)]
async fn fetch_std_upload_urls(
    m: &TransferManager,
    task_id: &str,
    upload_id: &str,
    parts: &[(u64, u64)],
    std_contexts: &BTreeMap<u64, StdSha1Ctx>,
    with_context: bool,
    token: &CancellationToken,
    generation: u64,
) -> Result<HashMap<u64, StdSignedPart>> {
    let body = build_std_get_upload_urls_body(task_id, upload_id, parts, std_contexts, with_context);
    for attempt in 0..3u32 {
        check(token)?;
        let res = cancellable(
            token,
            m.inner.core.post_in_session(
                generation,
                "/1/clouddrive/file/upload/getUploadUrls",
                body.clone(),
            ),
        )
        .await;
        match res {
            Ok(env) => return parse_std_batch_signed_parts(&env["data"], parts),
            Err(e)
                if attempt < 2
                    && (matches!(e.code.as_str(), "NETWORK" | "TIMEOUT" | "RATE_LIMIT")
                        || e.http_status.is_some_and(retryable_upload_status)) =>
            {
                let delay_ms = (400 * (1u64 << attempt)).min(2400);
                cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                    Ok(())
                })
                .await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

#[allow(clippy::too_many_arguments)]
async fn finish_std_and_confirm(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    cp: &mut Checkpoint,
    task_id: &str,
    fallback_phase: &str,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    tel.set_stage("finish_api");
    check(token)?;
    m.inner.core.ensure_session(generation)?;
    cp.phase = "finish_started".into();
    store_timed(m, id, cp, Some(tel))?;
    let body = build_std_finish_body(task_id, &cp.parts);

    let send_finish = || async {
        let pub_started = Instant::now();
        let res = m
            .inner
            .core
            .post_in_session(generation, "/1/clouddrive/file/upload/finish", body.clone())
            .await;
        tel.add_publish_ms(pub_started.elapsed().as_millis() as u64);
        res
    };

    let first_res = send_finish().await;
    match first_res {
        Ok(env) => {
            if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                cp.returned_fid = Some(fid.to_string());
            }
        }
        Err(first_err) => {
            if is_transient_recovery_error(&first_err) && !token.is_cancelled() {
                let mut last_err = first_err;
                let mut finished_ok = false;
                for delay_ms in [1200_u64, 2500_u64] {
                    let _ = cancellable(token, async {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        Ok(())
                    })
                    .await;
                    if finish_confirm_published(
                        m,
                        id,
                        parent,
                        name,
                        cp,
                        true,
                        Duration::from_secs(6),
                        token,
                        generation,
                        tel,
                    )
                    .await
                    .is_ok()
                    {
                        cp.phase = "result".into();
                        store_timed(m, id, cp, Some(tel))?;
                        return m.progress_with_telemetry(id, cp.size, cp.size, Some(tel));
                    }
                    if token.is_cancelled() {
                        return Err(last_err);
                    }
                    tel.inc_upload_recovery_retries();
                    match send_finish().await {
                        Ok(env) => {
                            if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                                cp.returned_fid = Some(fid.to_string());
                            }
                            finished_ok = true;
                            break;
                        }
                        Err(retry_err) => {
                            if is_complete_session_reset_error(&retry_err) {
                                return handle_dead_upload_session(
                                    m,
                                    id,
                                    parent,
                                    name,
                                    cp,
                                    true,
                                    retry_err,
                                    token,
                                    generation,
                                    tel,
                                )
                                .await;
                            }
                            if !is_transient_recovery_error(&retry_err) {
                                if is_definitive_rejection(&retry_err)
                                    && retry_err.http_status != Some(404)
                                {
                                    cp.phase = fallback_phase.into();
                                    store_timed(m, id, cp, Some(tel))?;
                                }
                                return Err(retry_err);
                            }
                            last_err = retry_err;
                        }
                    }
                }
                if !finished_ok {
                    return Err(last_err);
                }
            } else if is_upload_session_reset_error(&first_err) {
                return handle_dead_upload_session(
                    m,
                    id,
                    parent,
                    name,
                    cp,
                    true,
                    first_err,
                    token,
                    generation,
                    tel,
                )
                .await;
            } else {
                if is_definitive_rejection(&first_err) {
                    cp.phase = fallback_phase.into();
                    store_timed(m, id, cp, Some(tel))?;
                }
                return Err(first_err);
            }
        }
    }
    cp.phase = "result".into();
    store_timed(m, id, cp, Some(tel))?;
    tel.set_stage("confirm");
    m.progress_with_telemetry(id, cp.size, cp.size, Some(tel))?;
    finish_confirm_published(
        m,
        id,
        parent,
        name,
        cp,
        false,
        Duration::from_secs(30),
        token,
        generation,
        tel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn run_std_single_part_upload(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    local: &Path,
    stamp: &FileStamp,
    cp: &mut Checkpoint,
    mut signed: StdSignedPart,
    task_id: &str,
    upload_id: Option<&str>,
    rate_limit_bps: u64,
    allow_http: bool,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    let size = stamp.size;
    tel.set_chunk_size(size);
    tel.set_parallel(1);
    tel.set_strategy("std_single");
    tel.set_stage("put_parts");
    validate_std_upload_url(&signed.raw_url, allow_http)?;
    let rate = if rate_limit_bps == 0 {
        None
    } else {
        Some(Arc::new(UploadRate::new(rate_limit_bps.max(16 * 1024))))
    };
    let shared_file = Arc::new(std::fs::File::open(local).map_err(io_err)?);
    let read_started = Instant::now();
    let bytes = read_part_file(shared_file, local, stamp, size, 1, &cp.md5, token).await?;
    tel.add_upload_part_read_time(read_started.elapsed());
    let progress_mgr = m.clone();
    let task_id_owned = id.to_string();
    let on_progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |sent| {
        let _ = progress_mgr.progress(&task_id_owned, sent, size);
    });
    let empty_ctx = BTreeMap::new();
    let mut final_etag = None;
    let put_total_started = Instant::now();
    for attempt in 0..5u32 {
        check(token)?;
        if attempt > 0 {
            on_progress(0);
        }
        let put_started = Instant::now();
        let res = cancellable(
            token,
            put_std_part_with_http_fallback(
                &m.inner.engine.upload_client,
                &signed.raw_url,
                allow_http,
                &signed.headers,
                &signed.signature,
                bytes.clone(),
                &cp.md5,
                rate.clone(),
                Some(on_progress.clone()),
                Some(tel.as_ref()),
                Some(m.inner.engine.dns_pool.as_ref()),
            ),
        )
        .await;
        tel.add_upload_put_time(put_started.elapsed());
        match res {
            Ok(etag) => {
                final_etag = Some(etag);
                break;
            }
            Err(e)
                if attempt < 4
                    && (matches!(
                        e.code.as_str(),
                        "NETWORK" | "TIMEOUT" | "RATE_LIMIT" | "SIGNATURE_EXPIRED"
                    ) || e.http_status.is_some_and(retryable_upload_status)) =>
            {
                tel.inc_retry();
                if let Some(st) = e.http_status {
                    tel.set_http_status(st);
                }
                if e.code == "SIGNATURE_EXPIRED" {
                    if let Some(uid) = upload_id.filter(|s| !s.is_empty()) {
                        let auth_started = Instant::now();
                        let refreshed = match fetch_std_upload_urls(
                            m,
                            task_id,
                            uid,
                            &[(1, size)],
                            &empty_ctx,
                            false,
                            token,
                            generation,
                        )
                        .await
                        {
                            Ok(urls) => urls,
                            Err(refresh_err) if is_upload_session_reset_error(&refresh_err) => {
                                return handle_dead_upload_session(
                                    m,
                                    id,
                                    parent,
                                    name,
                                    cp,
                                    true,
                                    refresh_err,
                                    token,
                                    generation,
                                    tel,
                                )
                                .await;
                            }
                            Err(refresh_err) => return Err(refresh_err),
                        };
                        tel.add_upload_part_auth_time(auth_started.elapsed());
                        if let Some(next_signed) = refreshed.get(&1) {
                            signed = next_signed.clone();
                        }
                    } else {
                        // G14: Without `upload_id`, the single-part presigned URL cannot be
                        // refreshed in place. Since no part has been committed yet (`cp.parts`
                        // is empty), reset `pre`/`phase` durably so retry re-registers cleanly
                        // instead of deadlocking forever on the expired URL.
                        if reset_expired_std_single_checkpoint(cp) {
                            let _ = store_timed(m, id, cp, Some(tel));
                        }
                        return Err(e);
                    }
                }
                let base_ms = if e.code == "RATE_LIMIT" || e.http_status == Some(429) {
                    800
                } else {
                    400
                };
                cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis((base_ms * (1u64 << attempt)).min(4800)))
                        .await;
                    Ok(())
                })
                .await?;
            }
            Err(e) if is_upload_session_reset_error(&e) => {
                return handle_dead_upload_session(
                    m,
                    id,
                    parent,
                    name,
                    cp,
                    true,
                    e,
                    token,
                    generation,
                    tel,
                )
                .await;
            }
            Err(e) => return Err(e),
        }
    }
    tel.add_transfer_ms(put_total_started.elapsed().as_millis() as u64);
    let etag = final_etag.ok_or_else(|| err("SERVER", "标准单分片上传未获得 ETag"))?;
    if FileStamp::from(&fs::metadata(local).await.map_err(io_err)?)? != *stamp {
        return Err(err("CONFLICT", "本地文件在上传过程中发生变化，已停止提交"));
    }
    cp.parts.insert(1, etag);
    cp.phase = "completed".into();
    store_timed(m, id, cp, Some(tel))?;
    m.progress_with_telemetry(id, size, size, Some(tel))?;
    finish_std_and_confirm(
        m,
        id,
        parent,
        name,
        cp,
        task_id,
        "completed",
        token,
        generation,
        tel,
    )
    .await
}

enum StdMultipartOutcome {
    Completed,
    FallbackToLegacy,
}

#[allow(clippy::too_many_arguments)]
async fn run_std_multipart_upload(
    m: &TransferManager,
    id: &str,
    local: &Path,
    stamp: &FileStamp,
    cp: &mut Checkpoint,
    pre: &Value,
    task_id: &str,
    upload_id: &str,
    part_size: u64,
    count: u64,
    std_contexts: Arc<BTreeMap<u64, StdSha1Ctx>>,
    part_hashes: Arc<BTreeMap<u64, String>>,
    rate: Option<Arc<UploadRate>>,
    allow_http: bool,
    token: &CancellationToken,
    generation: u64,
    tel: &Arc<RunTelemetry>,
) -> Result<StdMultipartOutcome> {
    let size = stamp.size;
    let base_concurrency = compute_upload_concurrency(
        cp.parallel_requested,
        cp.parallel_disabled,
        m.inner.core.settings()["uploadPartConcurrency"].as_u64(),
        cp.part_thread,
        part_size,
    );
    let mut adaptive_concurrency = base_concurrency;
    tel.set_parallel(adaptive_concurrency);
    tel.set_strategy(if cp.parallel_disabled {
        "std_seq_fallback"
    } else if adaptive_concurrency > 1 {
        "std_parallel"
    } else {
        "std_seq"
    });
    tel.set_stage("put_parts");
    let with_context = cp.parallel_requested && !cp.parallel_disabled;
    let shared_file = Arc::new(std::fs::File::open(local).map_err(io_err)?);
    let local_arc = Arc::new(local.to_path_buf());
    let stamp_owned = stamp.clone();
    let task_id_arc = Arc::new(task_id.to_string());
    let upload_id_arc = Arc::new(upload_id.to_string());
    let pending = (1..=count)
        .filter(|n| !cp.parts.contains_key(n))
        .collect::<Vec<_>>();
    let mut uploaded = cp
        .parts
        .keys()
        .map(|n| part_size.min(size - (n - 1) * part_size))
        .sum::<u64>();
    m.progress_with_telemetry(id, uploaded, size, Some(tel))?;

    for batch in pending.chunks(STD_GET_UPLOAD_URLS_BATCH) {
            check(token)?;
            let batch_parts: Vec<(u64, u64)> = batch
                .iter()
                .map(|&pno| (pno, part_size.min(size - (pno - 1) * part_size)))
                .collect();
            let auth_started = Instant::now();
            let signed_res = fetch_std_upload_urls(
                m,
                task_id,
                upload_id,
                &batch_parts,
                &std_contexts,
                with_context,
                token,
                generation,
            )
            .await;
            tel.add_upload_part_auth_time(auth_started.elapsed());
            let signed_map = match signed_res {
                Ok(map) => {
                    for s in map.values() {
                        validate_std_upload_url(&s.raw_url, allow_http)?;
                    }
                    Arc::new(map)
                }
                Err(e) => {
                    if cp.parts.is_empty()
                        && has_legacy_oss_fields(pre)
                        && is_std_fallback_rejection(&e)
                    {
                        return Ok(StdMultipartOutcome::FallbackToLegacy);
                    }
                    return Err(e);
                }
            };

            let workers_token = token.child_token();
            let live = Arc::new(Mutex::new(LiveProgress::new(uploaded)));
            let batch_retries = Arc::new(std::sync::atomic::AtomicU32::new(0));
            let batch_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
            let launch = |number: u64| {
                let wtok = workers_token.clone();
                let live = live.clone();
                let manager = m.clone();
                let task_row_id = id.to_string();
                let shared_file = shared_file.clone();
                let local_arc = local_arc.clone();
                let stamp_owned = stamp_owned.clone();
                let task_id_arc = task_id_arc.clone();
                let upload_id_arc = upload_id_arc.clone();
                let std_contexts = std_contexts.clone();
                let part_hashes = part_hashes.clone();
                let signed_map = signed_map.clone();
                let rate = rate.clone();
                let tel = tel.clone();
                let batch_retries = batch_retries.clone();
                let batch_bytes = batch_bytes.clone();
                async move {
                    let _buffer = cancellable(&wtok, async {
                        manager
                            .inner
                            .engine
                            .upload_buffers
                            .acquire_many(part_size.div_ceil(1024) as u32)
                            .await
                            .map_err(|_| err("ABORTED", "上传已停止"))
                    })
                    .await?;
                    let expected_md5 = part_hashes
                        .get(&number)
                        .cloned()
                        .ok_or_else(|| err("CONTENT_MISMATCH", "缺少上传分片摘要"))?;
                    let read_started = Instant::now();
                    let bytes = read_part_file(
                        shared_file,
                        &local_arc,
                        &stamp_owned,
                        part_size,
                        number,
                        &expected_md5,
                        &wtok,
                    )
                    .await?;
                    tel.add_upload_part_read_time(read_started.elapsed());
                    let length = bytes.len() as u64;
                    let progress_mgr = manager.clone();
                    let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |sent| {
                        let mut guard = live.lock().unwrap();
                        let cur = guard.record(number, sent);
                        let _ = progress_mgr.progress(&task_row_id, cur, size);
                    });
                    let mut current_signed = signed_map
                        .get(&number)
                        .cloned()
                        .ok_or_else(|| err("SERVER", format!("缺少分片 {number} 的签名地址")))?;
                    for attempt in 0..5u32 {
                        check(&wtok)?;
                        if attempt > 0 {
                            progress(0);
                        }
                        let put_started = Instant::now();
                        let res = cancellable(
                            &wtok,
                            put_std_part_with_http_fallback(
                                &manager.inner.engine.upload_client,
                                &current_signed.raw_url,
                                allow_http,
                                &current_signed.headers,
                                &current_signed.signature,
                                bytes.clone(),
                                &expected_md5,
                                rate.clone(),
                                Some(progress.clone()),
                                Some(tel.as_ref()),
                                Some(manager.inner.engine.dns_pool.as_ref()),
                            ),
                        )
                        .await;
                        tel.add_upload_put_time(put_started.elapsed());
                        match res {
                            Ok(etag) => {
                                batch_bytes.fetch_add(length, std::sync::atomic::Ordering::Relaxed);
                                return Ok::<_, quark_core::Error>((number, length, etag));
                            }
                            Err(e)
                                if attempt < 4
                                    && (matches!(
                                        e.code.as_str(),
                                        "NETWORK" | "TIMEOUT" | "RATE_LIMIT" | "SIGNATURE_EXPIRED"
                                    ) || e.http_status.is_some_and(retryable_upload_status)) =>
                            {
                                batch_retries.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                tel.inc_retry();
                                if let Some(st) = e.http_status {
                                    tel.set_http_status(st);
                                }
                                if e.code == "SIGNATURE_EXPIRED" {
                                    let refresh_started = Instant::now();
                                    let refreshed = fetch_std_upload_urls(
                                        &manager,
                                        &task_id_arc,
                                        &upload_id_arc,
                                        &[(number, length)],
                                        &std_contexts,
                                        with_context,
                                        &wtok,
                                        generation,
                                    )
                                    .await?;
                                    tel.add_upload_part_auth_time(refresh_started.elapsed());
                                    if let Some(next_signed) = refreshed.get(&number) {
                                        validate_std_upload_url(&next_signed.raw_url, allow_http)?;
                                        current_signed = next_signed.clone();
                                    }
                                }
                                let base_ms = if e.code == "RATE_LIMIT" || e.http_status == Some(429) {
                                    800
                                } else {
                                    400
                                };
                                cancellable(&wtok, async {
                                    tokio::time::sleep(Duration::from_millis(
                                        (base_ms * (1u64 << attempt)).min(4800),
                                    ))
                                    .await;
                                    Ok(())
                                })
                                .await?;
                            }
                            Err(e) => return Err(e),
                        }
                    }
                    unreachable!()
                }
            };

            let mut unsaved_parts: u32 = 0;
            let mut last_flush = tokio::time::Instant::now();
            let live_done = live.clone();
            let put_start = Instant::now();
            let result = part_window(
                batch.to_vec(),
                adaptive_concurrency,
                &workers_token,
                launch,
                |number, length, etag| {
                    uploaded += length;
                    let cur = {
                        let mut guard = live_done.lock().unwrap();
                        guard.complete(number, uploaded)
                    };
                    cp.parts.insert(number, etag);
                    unsaved_parts += 1;
                    let should_flush = unsaved_parts >= 4
                        || last_flush.elapsed() >= Duration::from_millis(1500)
                        || cp.parts.len() as u64 == count;
                    if should_flush {
                        store_timed(m, id, cp, Some(tel))?;
                        unsaved_parts = 0;
                        last_flush = tokio::time::Instant::now();
                    }
                    m.progress_with_telemetry(id, cur, size, Some(tel))
                },
            )
            .await;
            let batch_elapsed = put_start.elapsed();
            tel.add_transfer_ms(batch_elapsed.as_millis() as u64);
            if unsaved_parts > 0 {
                store_timed(m, id, cp, Some(tel))?;
            }
            match result {
                Ok(()) => {
                    let retries = batch_retries.load(std::sync::atomic::Ordering::Relaxed);
                    let moved = batch_bytes.load(std::sync::atomic::Ordering::Relaxed);
                    if !cp.parallel_disabled && cp.parallel_requested && moved >= 32 * 1024 * 1024 {
                        let bps = moved as f64 / batch_elapsed.as_secs_f64().max(0.001);
                        let promoted = maybe_promote_high_uplink_concurrency(
                            adaptive_concurrency,
                            bps,
                            retries,
                            cp.part_thread,
                            part_size,
                        );
                        if promoted != adaptive_concurrency {
                            adaptive_concurrency = promoted;
                            tel.set_parallel(adaptive_concurrency);
                        }
                    }
                }
                Err(error)
                    if error.code == "PARALLEL_UNSUPPORTED"
                        && cp.parallel_requested
                        && !cp.parallel_disabled =>
                {
                    check(token)?;
                    reset_dead_upload_session(cp);
                    cp.parallel_disabled = true;
                    cp.std_disabled = true;
                    store_timed(m, id, cp, Some(tel))?;
                    return Err(err(
                        STD_FALLBACK_RETRY_CODE,
                        "标准并行上传不支持，自动切换传统顺序上传",
                    ));
                }
                Err(error) => return Err(error),
            }
        }
    if cp.parts.len() as u64 != count {
        return Err(err("CONTENT_MISMATCH", "上传分片未完整提交"));
    }
    if FileStamp::from(&fs::metadata(local).await.map_err(io_err)?)? != *stamp {
        return Err(err("CONFLICT", "本地文件在上传过程中发生变化，已停止提交"));
    }
    cp.phase = "completed".into();
    store_timed(m, id, cp, Some(tel))?;
    Ok(StdMultipartOutcome::Completed)
}

fn is_definitive_business_rejection(e: &quark_core::Error) -> bool {
    matches!(
        e.code.as_str(),
        "NEED_LOGIN"
            | "INVALID_ARG"
            | "FORBIDDEN"
            | "NO_SPACE"
            | "QUOTA_EXCEEDED"
            | "NAME_CONFLICT"
            | "CONFLICT"
            | "RATE_LIMIT"
            | "NOT_FOUND"
            | "SECRET_LOCKED"
            | "SECRET_NOT_SET"
    ) || matches!(e.biz_code, Some(32003 | 25003 | 25004 | 32004))
}

fn is_definitive_rejection(e: &quark_core::Error) -> bool {
    if let Some(status) = e.http_status {
        if retryable_upload_status(status) {
            return false;
        }
        if (400..500).contains(&status) {
            return true;
        }
        if !(200..300).contains(&status) {
            return false;
        }
    }
    is_definitive_business_rejection(e)
}

fn checkpoint_invariants_valid(cp: &Checkpoint) -> bool {
    if !cp.md5.is_empty()
        && (cp.md5.len() != 32
            || !cp.md5.bytes().all(|b| b.is_ascii_hexdigit())
            || cp.sha1.len() != 40
            || !cp.sha1.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return false;
    }
    if cp.pre.is_some()
        && (cp.phase.is_empty()
            || cp.baseline.is_none()
            || (cp.md5.is_empty() && cp.phase != "pre_prepared"))
    {
        return false;
    }
    if cp.pre.is_none()
        && ["pre_prepared", "prepared", "parts", "completed"].contains(&cp.phase.as_str())
    {
        return false;
    }
    true
}

pub(crate) async fn run(
    m: &TransferManager,
    id: &str,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    for pass in 0..2u8 {
        match run_once(m, id, token, tel).await {
            Ok(()) => return Ok(()),
            Err(e) if pass == 0 && e.code == STD_FALLBACK_RETRY_CODE => {
                check(token)?;
                tel.inc_upload_recovery_retries();
                continue;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

async fn run_once(
    m: &TransferManager,
    id: &str,
    token: &CancellationToken,
    tel: &Arc<RunTelemetry>,
) -> Result<()> {
    tel.set_stage("init");
    let generation = m.bound_generation()?;
    let task = m.task(id)?;
    if !m.task_belongs_to_current_account(&task) {
        return Err(err("ACCOUNT_MISMATCH", "传输所属账号已改变"));
    }
    m.inner.core.ensure_session(generation)?;
    tel.set_stage("init_path");
    let local = task.local_path.as_deref().map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| err("UPLOAD_SOURCE_PATH", "上传文件路径不可用，请重新选择文件"))?;
    let parent = task.pdir_fid.as_deref().unwrap_or("0");
    let name = resolve_upload_cloud_name(task.cloud_name.as_deref(), &local)?;
    tel.set_stage("init_checkpoint");
    let mut cp: Checkpoint = if task.checkpoint.as_object().is_some_and(|o| o.is_empty()) {
        Checkpoint::default()
    } else {
        serde_json::from_value(task.checkpoint.clone())
            .map_err(|_| err("LOCAL_IO", "上传进度格式无效，原记录已保留"))?
    };
    if !cp.phase.is_empty() || !cp.parts.is_empty() {
        tel.set_resumed(true);
    }
    if !checkpoint_invariants_valid(&cp) {
        return Err(err("LOCAL_IO", "上传进度缺少内容绑定信息，原记录已保留"));
    }
    if cp.phase == "result" {
        tel.set_strategy("confirm_only");
        tel.set_stage("confirm");
        tel.set_size(cp.size);
        return finish_confirm_published(
            m,
            id,
            parent,
            name,
            &cp,
            false,
            Duration::from_secs(30),
            token,
            generation,
            tel,
        )
        .await;
    }
    if [
        "pre_started",
        "hash_started",
        "complete_started",
        "finish_started",
    ]
    .contains(&cp.phase.as_str())
    {
        tel.set_stage("confirm_uncertain");
        tel.set_size(cp.size);
        // A crash or lost HTTP response at a mutating endpoint cannot safely be replayed blindly.
        // First recognize an attributable completed cloud file.
        if finish_confirm_published(
            m,
            id,
            parent,
            name,
            &cp,
            true,
            Duration::from_secs(10),
            token,
            generation,
            tel,
        )
        .await
        .is_ok()
        {
            cp.phase = "result".into();
            store_timed(m, id, &cp, Some(tel))?;
            return m.progress_with_telemetry(id, cp.size, cp.size, Some(tel));
        }
        // For `hash_started` specifically, if the destination folder cleanly confirms no matching
        // rapid-upload artifact exists yet and `pre` is pinned, rewind safely to `prepared` so retry
        // can complete rather than dead-ending on `COMMIT_UNCERTAIN`.
        if cp.phase == "hash_started" && cp.pre.is_some() && !token.is_cancelled() {
            if let Ok(files) = matching(m, parent, name, token, generation).await {
                if select_changed_items_in_parent(&files, Some(parent), &cp).is_empty()
                    && !has_unconfirmed_new_same_name_item(&files, &cp)
                {
                    cp.phase = "prepared".into();
                    store_timed(m, id, &cp, Some(tel))?;
                    tel.inc_upload_recovery_retries();
                }
            }
        }
        if cp.phase != "prepared" {
            check(token)?;
            m.inner.core.ensure_session(generation)?;
            return Err(err(
                "COMMIT_UNCERTAIN",
                "上次上传提交响应未确认，已保留进度；请核对目标目录后重新创建任务，避免重复上传",
            ));
        }
    }
    if !["", "pre_prepared", "prepared", "parts", "completed"].contains(&cp.phase.as_str()) {
        return Err(err("LOCAL_IO", "上传进度阶段无效，原记录已保留"));
    }
    // Once OSS completion is acknowledged, finishing that same task does not
    // need the local file to remain available. Its digest is already pinned.
    if cp.phase == "completed" {
        tel.set_size(cp.size);
        let pre = cp
            .pre
            .clone()
            .ok_or_else(|| err("LOCAL_IO", "上传进度缺少预登记信息"))?;
        let task_id = required(&pre, "task_id")?.to_owned();
        if cp.std_mode {
            return finish_std_and_confirm(
                m,
                id,
                parent,
                name,
                &mut cp,
                &task_id,
                "completed",
                token,
                generation,
                tel,
            )
            .await;
        }
        let key = required(&pre, "obj_key")?.to_owned();
        return finish_api_and_confirm(
            m,
            id,
            parent,
            name,
            &mut cp,
            &key,
            &task_id,
            "completed",
            token,
            generation,
            tel,
        )
        .await;
    }
    tel.set_stage("init_source");
    let source_started = Instant::now();
    let source = fs::metadata(&local).await
        .map_err(|error| {
            let message = match error.kind() {
                std::io::ErrorKind::NotFound => "上传源文件已移动或不存在，请重新选择",
                std::io::ErrorKind::PermissionDenied => "无法读取上传源文件，请检查访问权限",
                _ => "无法读取上传源文件",
            };
            let mut result = io_err(error);
            result.message = message.into();
            result
        }).and_then(|metadata| FileStamp::from(&metadata));
    tel.add_upload_source_check_time(source_started.elapsed());
    let stamp = source?;
    let size = stamp.size;
    tel.set_size(size);
    if (!cp.md5.is_empty() || cp.pre.is_some())
        && (cp.size != size
            || cp.modified != stamp.modified
            || cp
                .identity
                .as_ref()
                .is_some_and(|old| stamp.identity.as_ref() != Some(old)))
    {
        return Err(err(
            "CONFLICT",
            "本地文件在上传期间发生变化，请核对旧上传结果并重新创建任务",
        ));
    }
    cp.size = size;
    cp.modified = stamp.modified;
    cp.identity = stamp.identity.clone();
    m.progress_with_telemetry(id, 0, size, Some(tel))?;
    // For fresh large files (> 64 MiB), query baseline and `/upload/pre` first to obtain
    // the exact server `part_size` so we hash and extract part digests in a single pass.
    let resumed_part_size = (cp.phase == "parts" && size > 0)
        .then(|| validate_part_size(cp.part_size))
        .transpose()?;
    let mut inspected_part_size = resumed_part_size
        .or_else(|| (cp.part_size > 0).then(|| validate_part_size(cp.part_size).ok()).flatten())
        .or_else(|| {
            // G21: Predict the upgraded std part size (e.g. 8 MiB for 32–64 MiB files)
            // so fresh uploads avoid hashing the entire file from disk twice.
            let predicted = if cp.std_disabled {
                OBSERVED_PART_BYTES
            } else {
                choose_std_part_size(size, OBSERVED_PART_BYTES)
            };
            (size > 0 && size.div_ceil(predicted) <= 10_000).then_some(predicted)
        });
    let defer_initial_inspect =
        size > DEFER_INSPECT_MIN_BYTES && cp.pre.is_none() && cp.md5.is_empty();
    let needs_baseline = cp.baseline.is_none();
    let mut initial: Option<Inspection> = None;
    if defer_initial_inspect {
        if needs_baseline {
            tel.set_stage("baseline");
            let started = Instant::now();
            let (items, cache_mode) =
                resolve_upload_baseline(m, parent, name, token, generation).await?;
            tel.record_upload_baseline_time(started.elapsed());
            tel.set_upload_baseline_cache(cache_mode);
            cp.baseline = Some(items);
            store_timed(m, id, &cp, Some(tel))?;
        }
    } else {
        let needs_digest = cp.md5.is_empty();
        let baseline = async {
            if needs_baseline {
                let started = Instant::now();
                let result = resolve_upload_baseline(m, parent, name, token, generation).await;
                tel.record_upload_baseline_time(started.elapsed());
                match result {
                    Ok((items, cache_mode)) => {
                        tel.set_upload_baseline_cache(cache_mode);
                        Ok(Some(items))
                    }
                    Err(e) => Err(e),
                }
            } else {
                Ok(None)
            }
        };
        let inspect_source = async {
            if cp.phase == "pre_prepared" && needs_digest {
                Ok(None)
            } else {
                let started = Instant::now();
                let result = inspect(&local, &stamp, inspected_part_size, token).await?;
                tel.add_hash_ms(started.elapsed().as_millis() as u64);
                Ok(Some(result))
            }
        };
        let (baseline_res, inspection_res) = tokio::join!(baseline, inspect_source);
        tel.set_stage("baseline");
        if let Some(items) = baseline_res? {
            cp.baseline = Some(items);
        }
        if let Some(insp) = inspection_res? {
            tel.set_stage("inspect_initial");
            if needs_digest {
                cp.md5.clone_from(&insp.md5);
                cp.sha1.clone_from(&insp.sha1);
            } else if cp.md5 != insp.md5 || cp.sha1 != insp.sha1 {
                return Err(err(
                    "CONFLICT",
                    "本地文件内容已变化，已保留旧上传进度且不会重复建档",
                ));
            }
            initial = Some(insp);
        }
        if needs_baseline || (needs_digest && initial.is_some()) {
            store_timed(m, id, &cp, Some(tel))?;
        }
    }
    let mime = mime_guess::from_path(&local)
        .first_or_octet_stream()
        .essence_str()
        .to_string();
    let allow_http = m.inner.core.settings()["allowHttpTransfer"]
        .as_bool()
        .unwrap_or(false);
    if cp.pre.is_none() {
        tel.set_stage("pre");
        check(token)?;
        cp.parallel_requested = m.inner.core.settings()["uploadPartConcurrency"]
            .as_u64()
            .unwrap_or(DEFAULT_SAFE_UPLOAD_CONCURRENCY as u64)
            > 1;

        // M5.2: Small-file 3-RPC fast path (`pds_version="std"`, `upload_type="single_part"`).
        if !cp.std_disabled && cp.phase.is_empty() && size > 0 && size <= STD_SINGLE_PART_MAX_BYTES {
            if cp.md5.is_empty() {
                tel.set_stage("inspect_initial");
                let started = Instant::now();
                let insp = inspect(&local, &stamp, Some(size), token).await?;
                tel.add_hash_ms(started.elapsed().as_millis() as u64);
                cp.md5.clone_from(&insp.md5);
                cp.sha1.clone_from(&insp.sha1);
                inspected_part_size = Some(size);
                initial = Some(insp);
            }
            tel.set_stage("pre");
            cp.phase = "pre_started".into();
            store_timed(m, id, &cp, Some(tel))?;
            let pre_start = Instant::now();
            let std_single_res = m
                .inner
                .core
                .post_in_session(
                    generation,
                    "/1/clouddrive/file/upload/pre",
                    build_std_single_pre_body(
                        &cp.sha1,
                        &cp.md5,
                        parent,
                        size,
                        name,
                        &mime,
                        stamp.created_at_ms(),
                        stamp.updated_at_ms(),
                    ),
                )
                .await;
            tel.add_link_ms(pre_start.elapsed().as_millis() as u64);
            match std_single_res {
                Ok(env) if env["data"]["finish"].as_bool() == Some(true) => {
                    if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                        cp.returned_fid = Some(fid.to_string());
                    }
                    cp.std_mode = true;
                    cp.part_size = OBSERVED_PART_BYTES;
                    cp.pre = Some(env["data"].clone());
                    cp.phase = "result".into();
                    store_timed(m, id, &cp, Some(tel))?;
                    tel.set_chunk_size(size);
                    tel.set_rapid(true);
                    tel.set_strategy("rapid_std_single");
                    tel.set_stage("confirm");
                    m.progress_with_telemetry(id, size, size, Some(tel))?;
                    return finish_confirm_published(
                        m,
                        id,
                        parent,
                        name,
                        &cp,
                        false,
                        Duration::from_secs(30),
                        token,
                        generation,
                        tel,
                    )
                    .await;
                }
                Ok(env)
                    if env["data"]["task_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                        && parse_std_single_signed_part(&env["data"]).is_some() =>
                {
                    let signed = parse_std_single_signed_part(&env["data"]).unwrap();
                    let task_id_owned = env["data"]["task_id"].as_str().unwrap().to_string();
                    let upload_id_opt = env["data"]["upload_id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                        cp.returned_fid = Some(fid.to_string());
                    }
                    cp.std_mode = true;
                    cp.part_size = env["metadata"]["part_size"]
                        .as_u64()
                        .or_else(|| env["data"]["part_size"].as_u64())
                        .filter(|&s| validate_part_size(s).is_ok())
                        .unwrap_or(OBSERVED_PART_BYTES);
                    cp.part_thread = 1;
                    cp.pre = Some(env["data"].clone());
                    cp.phase = "parts".into();
                    store_timed(m, id, &cp, Some(tel))?;
                    return run_std_single_part_upload(
                        m,
                        id,
                        parent,
                        name,
                        &local,
                        &stamp,
                        &mut cp,
                        signed,
                        &task_id_owned,
                        upload_id_opt.as_deref(),
                        task.rate_limit_bps,
                        allow_http,
                        token,
                        generation,
                        tel,
                    )
                    .await;
                }
                Ok(env) if has_legacy_oss_fields(&env["data"]) => {
                    // Older/mock server ignored pds_version="std" and returned a valid legacy pre.
                    cp.std_mode = false;
                    cp.part_size = env["metadata"]["part_size"]
                        .as_u64()
                        .or_else(|| env["data"]["part_size"].as_u64())
                        .unwrap_or(0);
                    cp.part_thread = env["metadata"]["part_thread"]
                        .as_u64()
                        .or_else(|| env["data"]["part_thread"].as_u64())
                        .unwrap_or(4)
                        .max(1);
                    if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                        cp.returned_fid = Some(fid.to_string());
                    }
                    cp.pre = Some(env["data"].clone());
                    cp.phase = "prepared".into();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                Ok(_) => {
                    // Server lacked usable upload_urls and legacy fields; seamlessly fall back.
                    cp.phase.clear();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                Err(e) if is_std_fallback_rejection(&e) => {
                    cp.phase.clear();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                Err(e) => {
                    if is_definitive_rejection(&e) {
                        cp.phase.clear();
                        store_timed(m, id, &cp, Some(tel))?;
                    }
                    return Err(e);
                }
            }
        }

        // M5.3: Large-file `pds_version="std"` `multi_part` pre-registration (with seamless legacy fallback).
        if !cp.std_disabled && cp.pre.is_none() && size > STD_SINGLE_PART_MAX_BYTES {
            cp.phase = "pre_started".into();
            store_timed(m, id, &cp, Some(tel))?;
            let pre_start = Instant::now();
            let std_multi_res = m
                .inner
                .core
                .post_in_session(
                    generation,
                    "/1/clouddrive/file/upload/pre",
                    build_std_multi_pre_body(
                        parent,
                        size,
                        name,
                        &mime,
                        cp.parallel_requested && !cp.parallel_disabled,
                        stamp.created_at_ms(),
                        stamp.updated_at_ms(),
                    ),
                )
                .await;
            tel.add_link_ms(pre_start.elapsed().as_millis() as u64);
            match std_multi_res {
                Ok(env) => {
                    let is_finish = env["data"]["finish"].as_bool() == Some(true);
                    let has_std_ids = env["data"]["task_id"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty())
                        && env["data"]["upload_id"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty());
                    if is_finish || has_std_ids {
                        let raw_part_size = env["metadata"]["part_size"]
                            .as_u64()
                            .or_else(|| env["data"]["part_size"].as_u64())
                            .filter(|&v| v > 0)
                            .unwrap_or(OBSERVED_PART_BYTES);
                        cp.std_mode = !is_finish;
                        cp.legacy_part_size = raw_part_size;
                        cp.part_size = if is_finish {
                            raw_part_size
                        } else {
                            choose_std_part_size(size, raw_part_size)
                        };
                        cp.part_thread = env["metadata"]["part_thread"]
                            .as_u64()
                            .or_else(|| env["data"]["part_thread"].as_u64())
                            .unwrap_or(4)
                            .max(1);
                        if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                            cp.returned_fid = Some(fid.to_string());
                        }
                        cp.pre = Some(env["data"].clone());
                        cp.phase = if cp.md5.is_empty() {
                            "pre_prepared".into()
                        } else {
                            "prepared".into()
                        };
                        store_timed(m, id, &cp, Some(tel))?;
                    } else {
                        cp.phase.clear();
                        store_timed(m, id, &cp, Some(tel))?;
                    }
                }
                Err(e) if is_std_fallback_rejection(&e) => {
                    cp.phase.clear();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                Err(e) => {
                    if is_definitive_rejection(&e) {
                        cp.phase.clear();
                        store_timed(m, id, &cp, Some(tel))?;
                    }
                    return Err(e);
                }
            }
        }

        // Legacy `/file/upload/pre` flow (used for zero-byte files or whenever `std` pre fell back).
        if cp.pre.is_none() {
            cp.phase = "pre_started".into();
            store_timed(m, id, &cp, Some(tel))?;
            // Do not cancel an in-flight pre request: wait for its response so an accepted upload cannot be forgotten.
            let pre_start = Instant::now();
            let result = m
                .inner
                .core
                .post_in_session(
                    generation,
                    "/1/clouddrive/file/upload/pre",
                    build_legacy_pre_body(
                        parent,
                        size,
                        name,
                        &mime,
                        cp.parallel_requested && !cp.parallel_disabled,
                        stamp.created_at_ms(),
                        stamp.updated_at_ms(),
                    ),
                )
                .await;
            tel.add_link_ms(pre_start.elapsed().as_millis() as u64);
            let env = match result {
                Ok(env) => env,
                Err(e) => {
                    if is_definitive_rejection(&e) {
                        cp.phase.clear();
                        store_timed(m, id, &cp, Some(tel))?;
                    }
                    return Err(e);
                }
            };
            cp.std_mode = false;
            cp.part_size = env["metadata"]["part_size"]
                .as_u64()
                .or_else(|| env["data"]["part_size"].as_u64())
                .unwrap_or(0);
            cp.part_thread = env["metadata"]["part_thread"]
                .as_u64()
                .or_else(|| env["data"]["part_thread"].as_u64())
                .unwrap_or(4)
                .max(1);
            if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                cp.returned_fid = Some(fid.to_string());
            }
            cp.pre = Some(env["data"].clone());
            cp.phase = if cp.md5.is_empty() {
                "pre_prepared".into()
            } else {
                "prepared".into()
            };
            store_timed(m, id, &cp, Some(tel))?;
        }
    }
    tel.set_chunk_size(cp.part_size);
    let pre = cp.pre.clone().unwrap();
    if pre["finish"].as_bool() == Some(true) {
        if cp.md5.is_empty() {
            tel.set_stage("inspect_initial");
            let started = Instant::now();
            let insp = inspect(&local, &stamp, None, token).await?;
            tel.add_hash_ms(started.elapsed().as_millis() as u64);
            cp.md5.clone_from(&insp.md5);
            cp.sha1.clone_from(&insp.sha1);
        }
        tel.set_rapid(true);
        tel.set_strategy("rapid_pre");
        tel.set_stage("confirm");
        cp.phase = "result".into();
        store_timed(m, id, &cp, Some(tel))?;
        m.progress_with_telemetry(id, size, size, Some(tel))?;
        return finish_confirm_published(
            m,
            id,
            parent,
            name,
            &cp,
            false,
            Duration::from_secs(30),
            token,
            generation,
            tel,
        )
        .await;
    }
    if cp.phase == "pre_prepared" {
        if cp.md5.is_empty() || initial.is_none() {
            let target_part = (size > 0)
                .then(|| validate_part_size(cp.part_size).ok())
                .flatten();
            tel.set_stage("inspect_initial");
            let started = Instant::now();
            let insp = inspect(&local, &stamp, target_part, token).await?;
            tel.add_hash_ms(started.elapsed().as_millis() as u64);
            if cp.md5.is_empty() {
                cp.md5.clone_from(&insp.md5);
                cp.sha1.clone_from(&insp.sha1);
            } else if cp.md5 != insp.md5 || cp.sha1 != insp.sha1 {
                return Err(err(
                    "CONFLICT",
                    "本地文件内容已变化，已保留旧上传进度且不会重复建档",
                ));
            }
            inspected_part_size = target_part;
            initial = Some(insp);
        }
        cp.phase = "prepared".into();
        store_timed(m, id, &cp, Some(tel))?;
    }
    check(token)?;
    if cp.phase == "prepared" {
        tel.set_stage("update_hash");
        let hash_request = json!({"md5":cp.md5,"sha1":cp.sha1,"task_id":required(&pre,"task_id")?});
        check(token)?;
        cp.phase = "hash_started".into();
        store_timed(m, id, &cp, Some(tel))?;
        let hash_api_start = Instant::now();
        let mut hash_result = m
            .inner
            .core
            .post_in_session(generation, "/1/clouddrive/file/update/hash", hash_request.clone())
            .await;
        tel.add_link_ms(hash_api_start.elapsed().as_millis() as u64);
        if let Err(ref first_err) = hash_result {
            if is_transient_recovery_error(first_err) {
                let _ = cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis(1000)).await;
                    Ok(())
                })
                .await;
                if let Ok(files) = matching(m, parent, name, token, generation).await {
                    let changed = select_changed_items_in_parent(&files, Some(parent), &cp);
                    if changed.len() == 1 && verified_result(changed[0], &cp, true)? {
                        if let Some(fid) = changed[0]["fid"].as_str().filter(|s| !s.is_empty()) {
                            cp.returned_fid = Some(fid.to_string());
                        }
                        tel.set_rapid(true);
                        tel.set_strategy("rapid_hash");
                        tel.set_stage("confirm");
                        cp.phase = "result".into();
                        store_timed(m, id, &cp, Some(tel))?;
                        m.progress_with_telemetry(id, size, size, Some(tel))?;
                        return finish_confirm_published(
                            m,
                            id,
                            parent,
                            name,
                            &cp,
                            false,
                            Duration::from_secs(30),
                            token,
                            generation,
                            tel,
                        )
                        .await;
                    }
                    if changed.is_empty()
                        && !has_unconfirmed_new_same_name_item(&files, &cp)
                        && !token.is_cancelled()
                    {
                        tel.inc_upload_recovery_retries();
                        let retry_start = Instant::now();
                        hash_result = m
                            .inner
                            .core
                            .post_in_session(generation, "/1/clouddrive/file/update/hash", hash_request)
                            .await;
                        tel.add_link_ms(retry_start.elapsed().as_millis() as u64);
                    }
                }
            }
        }
        match hash_result {
            Ok(env) if env["data"]["finish"].as_bool() == Some(true) => {
                if let Some(fid) = env["data"]["fid"].as_str().filter(|s| !s.is_empty()) {
                    cp.returned_fid = Some(fid.to_string());
                }
                tel.set_rapid(true);
                tel.set_strategy("rapid_hash");
                tel.set_stage("confirm");
                cp.phase = "result".into();
                store_timed(m, id, &cp, Some(tel))?;
                m.progress_with_telemetry(id, size, size, Some(tel))?;
                return finish_confirm_published(
                    m,
                    id,
                    parent,
                    name,
                    &cp,
                    false,
                    Duration::from_secs(30),
                    token,
                    generation,
                    tel,
                )
                .await;
            }
            Ok(_) => {}
            Err(e) => {
                if is_upload_session_reset_error(&e) {
                    return handle_dead_upload_session(
                        m,
                        id,
                        parent,
                        name,
                        &mut cp,
                        false,
                        e,
                        token,
                        generation,
                        tel,
                    )
                    .await;
                }
                if is_definitive_rejection(&e) {
                    cp.phase = "prepared".into();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                return Err(e);
            }
        }
        cp.phase = "parts".into();
        store_timed(m, id, &cp, Some(tel))?;
    }
    let task_id = required(&pre, "task_id")?;
    if size == 0 {
        let key = required(&pre, "obj_key")?;
        tel.set_strategy("zero_byte");
        if cp.phase != "result" {
            return finish_api_and_confirm(
                m,
                id,
                parent,
                name,
                &mut cp,
                key,
                task_id,
                "parts",
                token,
                generation,
                tel,
            )
            .await;
        }
        tel.set_stage("confirm");
        return finish_confirm_published(
            m,
            id,
            parent,
            name,
            &cp,
            false,
            Duration::from_secs(30),
            token,
            generation,
            tel,
        )
        .await;
    }
    let mut part_size = validate_part_size(cp.part_size)?;
    if cp.phase == "parts" {
        // G14: Resumed `std` single_part uploads (with or without `upload_id`) must stay on
        // the single-part path and forward `upload_id` when present so expired URLs can refresh.
        if let Some((signed, upload_id_opt)) = resumed_std_single_part(&cp, &pre, size) {
            return run_std_single_part_upload(
                m,
                id,
                parent,
                name,
                &local,
                &stamp,
                &mut cp,
                signed,
                task_id,
                upload_id_opt.as_deref(),
                task.rate_limit_bps,
                allow_http,
                token,
                generation,
                tel,
            )
            .await;
        }
        let mut count = size.div_ceil(part_size);
        if count > 10_000 {
            return Err(err("INVALID_ARG", "服务端分片参数会超过 10000 片上限"));
        }
        let inspected = match initial {
            Some(insp) if inspected_part_size == Some(part_size) => insp,
            _ => {
                tel.set_stage("inspect_parts");
                let hash_start = Instant::now();
                let next = inspect(&local, &stamp, Some(part_size), token).await?;
                tel.add_hash_ms(hash_start.elapsed().as_millis() as u64);
                next
            }
        };
        if inspected.md5 != cp.md5 || inspected.sha1 != cp.sha1 {
            return Err(err("CONFLICT", "上传源文件内容已变化，已停止分片提交"));
        }
        for (number, tag) in &cp.parts {
            if !inspected
                .part_md5
                .get(number)
                .is_some_and(|expected| expected.eq_ignore_ascii_case(tag))
            {
                return Err(err(
                    "CONTENT_MISMATCH",
                    "已保存上传分片与本地内容不一致，已保留记录",
                ));
            }
        }
        // Per-task rate limiter (fixes H3: one slow task can no longer stall all other uploads).
        let rate = if task.rate_limit_bps == 0 {
            None
        } else {
            Some(Arc::new(UploadRate::new(task.rate_limit_bps.max(16 * 1024))))
        };
        let mut contexts = Arc::new(inspected.contexts);
        let std_contexts = Arc::new(inspected.std_contexts);
        let mut part_hashes = Arc::new(inspected.part_md5);
        let upload_id = required(&pre, "upload_id")?;

        let mut run_legacy_parts = !cp.std_mode;
        if cp.std_mode {
            match run_std_multipart_upload(
                m,
                id,
                &local,
                &stamp,
                &mut cp,
                &pre,
                task_id,
                upload_id,
                part_size,
                count,
                std_contexts,
                part_hashes.clone(),
                rate.clone(),
                allow_http,
                token,
                generation,
                tel,
            )
            .await
            {
                Ok(StdMultipartOutcome::Completed) => {}
                Ok(StdMultipartOutcome::FallbackToLegacy) => {
                    // G21: Restore server-specified legacy part_size instead of keeping the
                    // client-upgraded std part size (8/16 MiB) when falling back to legacy OSS.
                    cp.std_mode = false;
                    let legacy_ps = resolve_legacy_fallback_part_size(&cp, &pre);
                    if legacy_ps != part_size {
                        cp.part_size = legacy_ps;
                        part_size = legacy_ps;
                        count = size.div_ceil(part_size);
                        if count > 10_000 {
                            return Err(err("INVALID_ARG", "服务端分片参数会超过 10000 片上限"));
                        }
                        tel.set_chunk_size(part_size);
                        tel.set_stage("inspect_parts");
                        let hash_start = Instant::now();
                        let reinspected = inspect(&local, &stamp, Some(part_size), token).await?;
                        tel.add_hash_ms(hash_start.elapsed().as_millis() as u64);
                        if reinspected.md5 != cp.md5 || reinspected.sha1 != cp.sha1 {
                            return Err(err("CONFLICT", "上传源文件内容已变化，已停止分片提交"));
                        }
                        contexts = Arc::new(reinspected.contexts);
                        part_hashes = Arc::new(reinspected.part_md5);
                    }
                    store_timed(m, id, &cp, Some(tel))?;
                    run_legacy_parts = true;
                }
                Err(error) if is_upload_session_reset_error(&error) => {
                    return handle_dead_upload_session(
                        m,
                        id,
                        parent,
                        name,
                        &mut cp,
                        true,
                        error,
                        token,
                        generation,
                        tel,
                    )
                    .await;
                }
                Err(error) => return Err(error),
            }
        }
        if run_legacy_parts {
            let key = required(&pre, "obj_key")?;
            let bucket = required(&pre, "bucket")?;
            let base = oss_url(required(&pre, "upload_url")?, bucket, key)?;
            loop {
            let concurrency = compute_upload_concurrency(
                cp.parallel_requested,
                cp.parallel_disabled,
                m.inner.core.settings()["uploadPartConcurrency"].as_u64(),
                cp.part_thread,
                part_size,
            );
            tel.set_parallel(concurrency);
            tel.set_strategy(if cp.parallel_disabled {
                "seq_fallback"
            } else if concurrency > 1 {
                "parallel_oss"
            } else {
                "seq_oss"
            });
            tel.set_stage("put_parts");
            let with_context = cp.parallel_requested && !cp.parallel_disabled;
            let shared_file = Arc::new(std::fs::File::open(&local).map_err(io_err)?);
            let local_arc = Arc::new(local.clone());
            let stamp_owned = stamp.clone();
            let pre_arc = Arc::new(pre.clone());
            let base_arc = Arc::new(base.clone());
            let mime_arc = Arc::new(mime.clone());
            let bucket_arc = Arc::new(bucket.to_string());
            let key_arc = Arc::new(key.to_string());
            let upload_id_arc = Arc::new(upload_id.to_string());
            let rate = rate.clone();
            let workers_token = token.child_token();
            let pending = (1..=count)
                .filter(|n| !cp.parts.contains_key(n))
                .collect::<Vec<_>>();
            let mut uploaded = cp
                .parts
                .keys()
                .map(|n| part_size.min(size - (n - 1) * part_size))
                .sum::<u64>();
            m.progress_with_telemetry(id, uploaded, size, Some(tel))?;
            let signer = PartAuthSigner {
                manager: m.clone(),
                pre: pre_arc.clone(),
                mime: mime_arc.clone(),
                bucket: bucket_arc.clone(),
                key: key_arc.clone(),
                upload_id: upload_id_arc.clone(),
                contexts: contexts.clone(),
                with_context,
                generation,
            };
            // Spawn a fresh lookahead prefetcher per loop iteration when multiple parts remain,
            // so PARALLEL_UNSUPPORTED sequential fallback (with_context = false) never reuses
            // auths signed with X-Oss-Hash-Ctx.
            let prefetcher = (pending.len() > 1).then(|| {
                PartAuthPrefetcher::spawn(
                    pending.clone(),
                    concurrency,
                    &workers_token,
                    signer.clone(),
                )
            });
            let prefetch_handle = prefetcher.as_ref().map(PartAuthPrefetcher::handle);
            let live = Arc::new(Mutex::new(LiveProgress::new(uploaded)));
            let launch = |number: u64| {
                let wtok = workers_token.clone();
                let live = live.clone();
                let manager = m.clone();
                let task_id_owned = id.to_string();
                let shared_file = shared_file.clone();
                let local_arc = local_arc.clone();
                let stamp_owned = stamp_owned.clone();
                let pre_arc = pre_arc.clone();
                let base_arc = base_arc.clone();
                let mime_arc = mime_arc.clone();
                let bucket_arc = bucket_arc.clone();
                let key_arc = key_arc.clone();
                let upload_id_arc = upload_id_arc.clone();
                let contexts = contexts.clone();
                let part_hashes = part_hashes.clone();
                let rate = rate.clone();
                let tel = tel.clone();
                let signer = signer.clone();
                let prefetch_handle = prefetch_handle.clone();
                async move {
                    let _buffer = cancellable(&wtok, async {
                        manager
                            .inner.engine.upload_buffers
                            .acquire_many(part_size.div_ceil(1024) as u32)
                            .await
                            .map_err(|_| err("ABORTED", "上传已停止"))
                    })
                    .await?;
                    let expected_md5 = part_hashes
                        .get(&number)
                        .cloned()
                        .ok_or_else(|| err("CONTENT_MISMATCH", "缺少上传分片摘要"))?;
                    let context = if with_context {
                        contexts.get(&number).cloned()
                    } else {
                        None
                    };
                    // Overlap local disk read + MD5 check with taking prefetched auth
                    // (or inline /upload/auth fallback if stale/missing).
                    let read_fut = async {
                        let read_started = Instant::now();
                        let res = read_part_file(
                            shared_file,
                            &local_arc,
                            &stamp_owned,
                            part_size,
                            number,
                            &expected_md5,
                            &wtok,
                        )
                        .await;
                        tel.add_upload_part_read_time(read_started.elapsed());
                        res
                    };
                    let auth_fut = async {
                        let auth_started = Instant::now();
                        let res = resolve_part_auth(
                            prefetch_handle.as_ref(),
                            number,
                            &wtok,
                            || {
                                let signer = signer.clone();
                                let tok = wtok.clone();
                                async move {
                                    let entry = signer.sign(number, &tok).await;
                                    (entry.date, entry.auth)
                                }
                            },
                        )
                        .await;
                        tel.add_upload_part_auth_time(auth_started.elapsed());
                        res
                    };
                    // A transient signing error from the prefetched or overlapped attempt belongs
                    // to the same retry budget as attempts made inside put_part.
                    let (bytes, (init_date, init_auth)) = tokio::try_join!(read_fut, auth_fut)?;
                    let length = bytes.len() as u64;
                    let progress_mgr = manager.clone();
                    let progress: Arc<dyn Fn(u64) + Send + Sync> = Arc::new(move |sent| {
                        let mut guard = live.lock().unwrap();
                        let cur = guard.record(number, sent);
                        let _ = progress_mgr.progress(&task_id_owned, cur, size);
                    });
                    let etag = put_part(
                        &manager,
                        &pre_arc,
                        &base_arc,
                        &mime_arc,
                        &bucket_arc,
                        &key_arc,
                        &upload_id_arc,
                        number,
                        bytes,
                        &expected_md5,
                        context.as_deref(),
                        Some((init_date, init_auth)),
                        &wtok,
                        generation,
                        rate,
                        Some(progress),
                        Some(&tel),
                    )
                    .await?;
                    Ok::<_, quark_core::Error>((number, length, etag))
                }
            };
            let mut unsaved_parts: u32 = 0;
            let mut last_flush = tokio::time::Instant::now();
            let live_done = live.clone();
            let put_start = Instant::now();
            let result = part_window(
                pending,
                concurrency,
                &workers_token,
                launch,
                |number, length, etag| {
                    uploaded += length;
                    let cur = {
                        let mut guard = live_done.lock().unwrap();
                        guard.complete(number, uploaded)
                    };
                    cp.parts.insert(number, etag);
                    unsaved_parts += 1;
                    let should_flush = unsaved_parts >= 4
                        || last_flush.elapsed() >= Duration::from_millis(1500)
                        || cp.parts.len() as u64 == count;
                    if should_flush {
                        store_timed(m, id, &cp, Some(tel))?;
                        unsaved_parts = 0;
                        last_flush = tokio::time::Instant::now();
                    }
                    m.progress_with_telemetry(id, cur, size, Some(tel))
                },
            )
            .await;
            tel.add_transfer_ms(put_start.elapsed().as_millis() as u64);
            if let Some(prefetcher) = prefetcher {
                prefetcher.shutdown().await;
            }
            if unsaved_parts > 0 {
                store_timed(m, id, &cp, Some(tel))?;
            }
            match result {
                Ok(()) => break,
                Err(error)
                    if error.code == "PARALLEL_UNSUPPORTED"
                        && cp.parallel_requested
                        && !cp.parallel_disabled =>
                {
                    check(token)?;
                    cp.parallel_disabled = true;
                    // Reuse the exact same multipart upload, overwriting its
                    // parts in ascending order. Never repeat upload/pre here.
                    cp.parts.clear();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                Err(error) if is_upload_session_reset_error(&error) => {
                    return handle_dead_upload_session(
                        m,
                        id,
                        parent,
                        name,
                        &mut cp,
                        false,
                        error,
                        token,
                        generation,
                        tel,
                    )
                    .await;
                }
                Err(error) => return Err(error),
            }
        }
        if cp.parts.len() as u64 != count {
            return Err(err("CONTENT_MISMATCH", "上传分片未完整提交"));
        }
        // Every part was already MD5-verified on read + ETag-verified by OSS + FileStamp-checked before/after read.
        // Re-verify FileStamp here instead of a redundant 4th full-disk read + hash pass (P1).
        if FileStamp::from(&fs::metadata(&local).await.map_err(io_err)?)? != stamp {
            return Err(err("CONFLICT", "本地文件在上传过程中发生变化，已停止提交"));
        }
        tel.set_stage("complete_oss");
        let parts: Vec<_> = cp.parts.iter().map(|(n, tag)| (*n, tag.clone())).collect();
        let xml = xml(&parts);
        let digest = STANDARD.encode(Md5::digest(xml.as_bytes()));
        let callback = STANDARD.encode(
            serde_json::to_vec(&pre["callback"]).map_err(|_| err("SERVER", "上传回调格式无效"))?,
        );
        let mut complete_url = base.clone();
        complete_url.query_pairs_mut().append_pair("uploadId", upload_id);
        check(token)?;
        m.inner.core.ensure_session(generation)?;
        cp.phase = "complete_started".into();
        store_timed(m, id, &cp, Some(tel))?;

        let send_complete = || async {
            let pub_started = Instant::now();
            let date = httpdate::fmt_http_date(SystemTime::now());
            let auth = signature(
                m,
                &pre,
                complete_meta(&digest, &date, &callback, bucket, key, upload_id),
                token,
                generation,
            )
            .await?;
            let response = m
                .inner
                .engine
                .upload_client
                .post(complete_url.clone())
                .header("authorization", auth)
                .header("content-md5", digest.as_str())
                .header("content-type", "application/xml")
                .header("x-oss-callback", callback.as_str())
                .header("x-oss-date", date)
                .header("x-oss-user-agent", OSS_USER_AGENT)
                .body(xml.clone())
                .timeout(Duration::from_secs(300))
                .send()
                .await
                .map_err(net_err);
            let res = match response {
                Ok(resp) if !resp.status().is_success() => {
                    let status = resp.status().as_u16();
                    tel.set_http_status(status);
                    let mut error = err("SERVER", format!("对象存储完成上传返回 HTTP {status}"));
                    error.http_status = Some(status);
                    if is_definitive_rejection(&error) {
                        let text = small_response(resp).await?;
                        if let Some(code) = parse_oss_error_code(&text) {
                            if status == 404 && code.eq_ignore_ascii_case("NoSuchUpload") {
                                error.code = "NO_SUCH_UPLOAD".into();
                            }
                            error.message.push_str(&format!(" ({code})"));
                        }
                    }
                    Err(error)
                }
                Ok(resp) => {
                    let text = small_response(resp).await?;
                    validate_completion(&text)?;
                    Ok(())
                }
                Err(e) => Err(e),
            };
            tel.add_publish_ms(pub_started.elapsed().as_millis() as u64);
            res
        };

        let first_complete = send_complete().await;
        if let Err(first_err) = first_complete {
            if is_transient_recovery_error(&first_err) && !token.is_cancelled() {
                let mut last_err = first_err;
                let mut completed_ok = false;
                for delay_ms in [1200_u64, 2500_u64] {
                    let _ = cancellable(token, async {
                        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                        Ok(())
                    })
                    .await;
                    if finish_confirm_published(
                        m,
                        id,
                        parent,
                        name,
                        &cp,
                        true,
                        Duration::from_secs(6),
                        token,
                        generation,
                        tel,
                    )
                    .await
                    .is_ok()
                    {
                        cp.phase = "result".into();
                        store_timed(m, id, &cp, Some(tel))?;
                        return m.progress_with_telemetry(id, cp.size, cp.size, Some(tel));
                    }
                    if token.is_cancelled() {
                        return Err(last_err);
                    }
                    tel.inc_upload_recovery_retries();
                    match send_complete().await {
                        Ok(()) => {
                            completed_ok = true;
                            break;
                        }
                        Err(retry_err) => {
                            if is_complete_session_reset_error(&retry_err) {
                                return handle_dead_upload_session(
                                    m,
                                    id,
                                    parent,
                                    name,
                                    &mut cp,
                                    false,
                                    retry_err,
                                    token,
                                    generation,
                                    tel,
                                )
                                .await;
                            }
                            if !is_transient_recovery_error(&retry_err) {
                                if is_definitive_rejection(&retry_err)
                                    && retry_err.http_status != Some(404)
                                {
                                    cp.phase = "parts".into();
                                    store_timed(m, id, &cp, Some(tel))?;
                                }
                                return Err(retry_err);
                            }
                            last_err = retry_err;
                        }
                    }
                }
                if !completed_ok {
                    return Err(last_err);
                }
            } else if is_upload_session_reset_error(&first_err) {
                return handle_dead_upload_session(
                    m,
                    id,
                    parent,
                    name,
                    &mut cp,
                    false,
                    first_err,
                    token,
                    generation,
                    tel,
                )
                .await;
            } else {
                if is_definitive_rejection(&first_err) {
                    cp.phase = "parts".into();
                    store_timed(m, id, &cp, Some(tel))?;
                }
                return Err(first_err);
            }
        }
        cp.phase = "completed".into();
        store_timed(m, id, &cp, Some(tel))?;
        }
    }
    if cp.phase == "completed" {
        if cp.std_mode {
            return finish_std_and_confirm(
                m,
                id,
                parent,
                name,
                &mut cp,
                task_id,
                "completed",
                token,
                generation,
                tel,
            )
            .await;
        }
        let key = required(&pre, "obj_key")?;
        return finish_api_and_confirm(
            m,
            id,
            parent,
            name,
            &mut cp,
            key,
            task_id,
            "completed",
            token,
            generation,
            tel,
        )
        .await;
    }
    tel.set_stage("confirm");
    m.progress_with_telemetry(id, size, size, Some(tel))?;
    finish_confirm_published(
        m,
        id,
        parent,
        name,
        &cp,
        false,
        Duration::from_secs(30),
        token,
        generation,
        tel,
    )
    .await
}
fn compute_upload_concurrency(
    parallel_requested: bool,
    parallel_disabled: bool,
    local_setting: Option<u64>,
    server_part_thread: u64,
    part_size: u64,
) -> usize {
    if !parallel_requested || parallel_disabled {
        return 1;
    }
    let cap = MAX_SAFE_UPLOAD_CONCURRENCY as u64;
    // Live 100 Mbps uplink benchmarks peak at c=3 (9.77-11.24 MiB/s) and collapse -67% at c=6.
    // Map omitted setting or legacy default (4) to c=3; allow 5..=6 only when explicitly configured.
    let effective_local = match local_setting {
        None | Some(4) => DEFAULT_SAFE_UPLOAD_CONCURRENCY as u64,
        Some(v) => v,
    };
    let local_cap = effective_local.clamp(1, cap) as usize;
    let server_cap = server_part_thread.clamp(1, cap) as usize;
    let mem_cap = ((256 * 1024 * 1024) / part_size.max(1)).clamp(1, cap) as usize;
    local_cap.min(server_cap).min(mem_cap).max(1)
}

fn maybe_promote_high_uplink_concurrency(
    current: usize,
    observed_bps: f64,
    retries: u32,
    server_part_thread: u64,
    part_size: u64,
) -> usize {
    if retries > 0 || observed_bps <= HIGH_UPLINK_PROMOTE_BPS {
        return current;
    }
    let cap = MAX_SAFE_UPLOAD_CONCURRENCY as u64;
    let server_cap = server_part_thread.clamp(1, cap) as usize;
    let mem_cap = ((256 * 1024 * 1024) / part_size.max(1)).clamp(1, cap) as usize;
    let max_allowed = server_cap.min(mem_cap).clamp(1, MAX_SAFE_UPLOAD_CONCURRENCY);
    current.saturating_add(1).min(max_allowed)
}

fn prefetch_lookahead_window(concurrency: usize) -> usize {
    concurrency.saturating_mul(2).clamp(2, 6)
}

fn prefetch_max_inflight(concurrency: usize) -> usize {
    concurrency.clamp(2, PREFETCH_AUTH_MAX_INFLIGHT)
}

struct PrefetchedAuth {
    date: String,
    auth: Result<String>,
    fetched_at: Instant,
}

#[derive(Clone)]
struct PartAuthSigner {
    manager: TransferManager,
    pre: Arc<Value>,
    mime: Arc<String>,
    bucket: Arc<String>,
    key: Arc<String>,
    upload_id: Arc<String>,
    contexts: Arc<BTreeMap<u64, String>>,
    with_context: bool,
    generation: u64,
}

impl PartAuthSigner {
    async fn sign(&self, number: u64, token: &CancellationToken) -> PrefetchedAuth {
        let context = if self.with_context {
            self.contexts.get(&number).map(String::as_str)
        } else {
            None
        };
        let date = httpdate::fmt_http_date(SystemTime::now());
        // Capture fetched_at alongside `date` (before the network RTT) so the 600s staleness
        // window conservatively tracks the signed x-oss-date timestamp.
        let fetched_at = Instant::now();
        let auth = signature(
            &self.manager,
            &self.pre,
            put_meta_with_ctx(
                &self.mime,
                &date,
                &self.bucket,
                &self.key,
                number,
                &self.upload_id,
                context,
            ),
            token,
            self.generation,
        )
        .await;
        PrefetchedAuth {
            date,
            auth,
            fetched_at,
        }
    }
}

enum PrefetchSlot {
    Receiver(tokio::sync::oneshot::Receiver<PrefetchedAuth>),
    Waiting(tokio::sync::oneshot::Sender<PrefetchedAuth>),
}

struct PrefetchState {
    pending_for_driver: HashSet<u64>,
    slots: HashMap<u64, PrefetchSlot>,
    closed: bool,
}

struct PrefetcherInner {
    state: Mutex<PrefetchState>,
    window_slots: tokio::sync::Semaphore,
    max_age: Duration,
}

struct PrefetchCloseGuard {
    inner: Arc<PrefetcherInner>,
}

impl Drop for PrefetchCloseGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.inner.state.lock() {
            guard.closed = true;
            guard.pending_for_driver.clear();
            // Drop any Waiting(Sender) so blocked consumers wake immediately, while retaining
            // already-populated Receiver entries for the remaining tail parts.
            guard
                .slots
                .retain(|_, slot| matches!(slot, PrefetchSlot::Receiver(_)));
        }
    }
}

#[derive(Clone)]
struct PartAuthHandle {
    inner: Arc<PrefetcherInner>,
}

impl PartAuthHandle {
    async fn take_with_clock(
        &self,
        number: u64,
        token: &CancellationToken,
        now_fn: impl FnOnce() -> Instant,
    ) -> Result<Option<(String, Result<String>)>> {
        check(token)?;
        let rx = {
            let mut guard = self.inner.state.lock().unwrap();
            match guard.slots.get(&number) {
                Some(PrefetchSlot::Receiver(_)) => {
                    let Some(PrefetchSlot::Receiver(rx)) = guard.slots.remove(&number) else {
                        unreachable!()
                    };
                    Some(rx)
                }
                Some(PrefetchSlot::Waiting(_)) => None,
                None => {
                    if !guard.closed && guard.pending_for_driver.contains(&number) {
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        guard.slots.insert(number, PrefetchSlot::Waiting(tx));
                        Some(rx)
                    } else {
                        None
                    }
                }
            }
        };
        let Some(rx) = rx else {
            return Ok(None);
        };
        // Releasing one slot when a consumer claims a part keeps unconsumed lookahead <= window.
        self.inner.window_slots.add_permits(1);
        let entry = match cancellable(token, async { Ok(rx.await) }).await? {
            Ok(entry) => entry,
            Err(_) => {
                check(token)?;
                return Ok(None);
            }
        };
        check(token)?;
        if now_fn().saturating_duration_since(entry.fetched_at) < self.inner.max_age {
            Ok(Some((entry.date, entry.auth)))
        } else {
            Ok(None)
        }
    }
}

struct PartAuthPrefetcher {
    handle: PartAuthHandle,
    token: CancellationToken,
    driver: Option<tokio::task::JoinHandle<()>>,
}

impl PartAuthPrefetcher {
    fn spawn(
        pending: Vec<u64>,
        concurrency: usize,
        parent_token: &CancellationToken,
        signer: PartAuthSigner,
    ) -> Self {
        Self::spawn_with_signer(
            pending,
            concurrency,
            PREFETCH_AUTH_MAX_AGE,
            parent_token,
            move |number, tok| {
                let signer = signer.clone();
                async move { signer.sign(number, &tok).await }
            },
        )
    }

    fn spawn_with_signer<F, Fut>(
        pending: Vec<u64>,
        concurrency: usize,
        max_age: Duration,
        parent_token: &CancellationToken,
        signer: F,
    ) -> Self
    where
        F: Fn(u64, CancellationToken) -> Fut + Send + Sync + 'static,
        Fut: std::future::Future<Output = PrefetchedAuth> + Send + 'static,
    {
        let lookahead = prefetch_lookahead_window(concurrency);
        let max_inflight = prefetch_max_inflight(concurrency);
        let token = parent_token.child_token();
        let pending_set: HashSet<u64> = pending.iter().copied().collect();
        let inner = Arc::new(PrefetcherInner {
            state: Mutex::new(PrefetchState {
                pending_for_driver: pending_set,
                slots: HashMap::with_capacity(lookahead),
                closed: false,
            }),
            window_slots: tokio::sync::Semaphore::new(lookahead),
            max_age,
        });
        let driver_inner = inner.clone();
        let driver_token = token.clone();
        let signer = Arc::new(signer);
        let driver = tokio::spawn(async move {
            let _close_guard = PrefetchCloseGuard {
                inner: driver_inner.clone(),
            };
            let mut inflight = JoinSet::new();
            'dispatch: for number in pending {
                loop {
                    tokio::select! {
                        biased;
                        _ = driver_token.cancelled() => break 'dispatch,
                        permit = driver_inner.window_slots.acquire() => match permit {
                            Ok(p) => {
                                p.forget();
                                break;
                            }
                            Err(_) => break 'dispatch,
                        },
                        Some(_) = inflight.join_next(), if !inflight.is_empty() => {}
                    }
                }
                while inflight.len() >= max_inflight {
                    tokio::select! {
                        biased;
                        _ = driver_token.cancelled() => break 'dispatch,
                        _ = inflight.join_next() => {}
                    }
                }
                if driver_token.is_cancelled() {
                    break 'dispatch;
                }
                let tx = {
                    let mut guard = driver_inner.state.lock().unwrap();
                    if !guard.pending_for_driver.remove(&number) {
                        driver_inner.window_slots.add_permits(1);
                        continue;
                    }
                    match guard.slots.remove(&number) {
                        Some(PrefetchSlot::Waiting(tx)) => tx,
                        Some(PrefetchSlot::Receiver(rx)) => {
                            guard.slots.insert(number, PrefetchSlot::Receiver(rx));
                            driver_inner.window_slots.add_permits(1);
                            continue;
                        }
                        None => {
                            let (tx, rx) = tokio::sync::oneshot::channel();
                            guard.slots.insert(number, PrefetchSlot::Receiver(rx));
                            tx
                        }
                    }
                };
                if tx.is_closed() {
                    continue;
                }
                let rpc_token = driver_token.clone();
                let rpc_signer = signer.clone();
                inflight.spawn(async move {
                    tokio::select! {
                        biased;
                        _ = rpc_token.cancelled() => {}
                        entry = rpc_signer(number, rpc_token.clone()) => {
                            if !rpc_token.is_cancelled() {
                                let _ = tx.send(entry);
                            }
                        }
                    }
                });
            }
            if driver_token.is_cancelled() {
                inflight.abort_all();
                while inflight.join_next().await.is_some() {}
            } else {
                loop {
                    tokio::select! {
                        biased;
                        _ = driver_token.cancelled() => {
                            inflight.abort_all();
                            while inflight.join_next().await.is_some() {}
                            break;
                        }
                        next = inflight.join_next() => {
                            if next.is_none() {
                                break;
                            }
                        }
                    }
                }
            }
        });
        Self {
            handle: PartAuthHandle { inner },
            token,
            driver: Some(driver),
        }
    }

    fn handle(&self) -> PartAuthHandle {
        self.handle.clone()
    }

    async fn shutdown(mut self) {
        self.token.cancel();
        if let Some(driver) = self.driver.take() {
            let _ = driver.await;
        }
    }
}

impl Drop for PartAuthPrefetcher {
    fn drop(&mut self) {
        self.token.cancel();
        if let Some(driver) = self.driver.take() {
            driver.abort();
        }
    }
}

async fn resolve_part_auth<F, Fut>(
    prefetch: Option<&PartAuthHandle>,
    number: u64,
    token: &CancellationToken,
    fallback: F,
) -> Result<(String, Result<String>)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = (String, Result<String>)>,
{
    resolve_part_auth_with_clock(prefetch, number, token, Instant::now, fallback).await
}

async fn resolve_part_auth_with_clock<F, Fut>(
    prefetch: Option<&PartAuthHandle>,
    number: u64,
    token: &CancellationToken,
    now_fn: impl FnOnce() -> Instant,
    fallback: F,
) -> Result<(String, Result<String>)>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = (String, Result<String>)>,
{
    if let Some(handle) = prefetch {
        if let Some(pair) = handle.take_with_clock(number, token, now_fn).await? {
            return Ok(pair);
        }
    }
    check(token)?;
    Ok(fallback().await)
}

async fn part_window<F, Fut, S>(
    pending: Vec<u64>,
    concurrency: usize,
    workers_token: &CancellationToken,
    launch: F,
    mut save: S,
) -> Result<()>
where
    F: Fn(u64) -> Fut,
    Fut: std::future::Future<Output = Result<(u64, u64, String)>> + Send + 'static,
    S: FnMut(u64, u64, String) -> Result<()>,
{
    if concurrency == 0 {
        return Err(err("INVALID_ARG", "上传并发数必须大于零"));
    }
    check(workers_token)?;
    let mut pending = pending.into_iter();
    let mut work = JoinSet::new();
    for number in pending.by_ref().take(concurrency) {
        work.spawn(launch(number));
    }
    let mut failure = None;
    while let Some(joined) = work.join_next().await {
        let result = joined.unwrap_or_else(|_| Err(err("SYSTEM", "上传分片任务异常退出")));
        match result {
            Ok((number, length, etag)) => {
                if let Err(error) = save(number, length, etag) {
                    if failure.is_none() {
                        failure = Some(error);
                        workers_token.cancel();
                    }
                }
            }
            Err(error) => {
                // Cancellation of sibling PUTs must not mask the real failure,
                // including the signal to retry this upload sequentially.
                if failure.is_none() || (failure.as_ref().is_some_and(|e| e.code == "PARALLEL_UNSUPPORTED")
                    && !matches!(error.code.as_str(), "ABORTED" | "PARALLEL_UNSUPPORTED")) {
                    failure = Some(error);
                    workers_token.cancel();
                }
            }
        }
        // Stop issuing new PUTs on first failure and cancel siblings immediately (H6).
        if failure.is_none() && !workers_token.is_cancelled() {
            if let Some(number) = pending.next() {
                work.spawn(launch(number));
            }
        }
    }
    failure.map_or_else(|| check(workers_token), Err)
}

fn read_exact_at(file: &std::fs::File, mut offset: u64, mut buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)?;
        let _ = (&mut offset, &mut buf);
        Ok(())
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        while !buf.is_empty() {
            let n = file.seek_read(buf, offset)?;
            if n == 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "read_exact_at reached EOF",
                ));
            }
            offset += n as u64;
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

async fn read_part_file(
    file: Arc<std::fs::File>,
    path: &Path,
    stamp: &FileStamp,
    part_size: u64,
    number: u64,
    expected_md5: &str,
    token: &CancellationToken,
) -> Result<bytes::Bytes> {
    check(token)?;
    let start = number
        .checked_sub(1)
        .and_then(|n| n.checked_mul(part_size))
        .filter(|start| *start < stamp.size)
        .ok_or_else(|| err("CONTENT_MISMATCH", "上传分片范围无效"))?;
    let path_buf = path.to_path_buf();
    let stamp = stamp.clone();
    let expected_md5 = expected_md5.to_owned();
    let tok = token.clone();
    tokio::task::spawn_blocking(move || -> Result<bytes::Bytes> {
        check(&tok)?;
        if FileStamp::from(&std::fs::metadata(&path_buf).map_err(io_err)?)? != stamp {
            return Err(err("CONFLICT", "本地文件在上传期间发生变化，已停止提交"));
        }
        if FileStamp::from(&file.metadata().map_err(io_err)?)? != stamp {
            return Err(err("CONFLICT", "本地上传文件已被替换"));
        }
        let mut bytes = vec![0u8; part_size.min(stamp.size - start) as usize];
        read_exact_at(&file, start, &mut bytes).map_err(io_err)?;
        check(&tok)?;
        if !format!("{:x}", Md5::digest(&bytes)).eq_ignore_ascii_case(&expected_md5) {
            return Err(err("CONFLICT", "本地上传分片内容已变化，已停止传输"));
        }
        if FileStamp::from(&std::fs::metadata(&path_buf).map_err(io_err)?)? != stamp {
            return Err(err("CONFLICT", "本地文件在上传期间发生变化，已停止提交"));
        }
        Ok(bytes.into())
    })
    .await
    .map_err(|_| err("LOCAL_IO", "读取上传分片失败"))?
}

#[cfg(test)]
async fn read_part(
    path: &Path,
    stamp: &FileStamp,
    part_size: u64,
    number: u64,
    expected_md5: &str,
    token: &CancellationToken,
) -> Result<bytes::Bytes> {
    let file = Arc::new(std::fs::File::open(path).map_err(io_err)?);
    read_part_file(file, path, stamp, part_size, number, expected_md5, token).await
}

async fn small_response(mut response: reqwest::Response) -> Result<String> {
    const MAX: usize = 64 * 1024;
    if response.content_length().is_some_and(|n| n > MAX as u64) {
        return Err(err("SERVER", "对象存储响应过大"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(net_err)? {
        if body.len().saturating_add(chunk.len()) > MAX {
            return Err(err("SERVER", "对象存储响应过大"));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| err("SERVER", "对象存储响应编码无效"))
}

fn validate_completion(text: &str) -> Result<()> {
    let lower = text.trim().to_ascii_lowercase();
    if lower.contains("<error") || lower.is_empty() {
        return Err(err("SERVER", "对象存储没有确认完成上传"));
    }
    if lower.contains("<completemultipartuploadresult") {
        return Ok(());
    }
    if let Ok(value) = serde_json::from_str::<Value>(text) {
        if value.as_object().is_some_and(|o| !o.is_empty())
            && value["success"] != false
            && !value["code"]
                .as_i64()
                .is_some_and(|code| code != 0 && code != 200)
            && !value["status"].as_str().is_some_and(|s| {
                ["error", "failed", "fail"].contains(&s.to_ascii_lowercase().as_str())
            })
        {
            return Ok(());
        }
    }
    Err(err(
        "SERVER",
        "对象存储完成响应未通过检查，已保留待确认进度",
    ))
}

#[allow(clippy::too_many_arguments)]
async fn put_part(
    m: &TransferManager,
    pre: &Value,
    base: &reqwest::Url,
    mime: &str,
    bucket: &str,
    key: &str,
    upload_id: &str,
    number: u64,
    bytes: bytes::Bytes,
    expected_md5: &str,
    hash_context: Option<&str>,
    mut initial_auth: Option<(String, Result<String>)>,
    token: &CancellationToken,
    generation: u64,
    rate: Option<Arc<UploadRate>>,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
) -> Result<String> {
    for attempt in 0..5u32 {
        check(token)?;
        if attempt > 0 {
            if let Some(progress) = &on_progress {
                progress(0);
            }
        }
        let prefetched = initial_auth.take();
        let result = async {
            let (date, auth) = if let Some((date, auth)) = prefetched {
                (date, auth?)
            } else {
                let date = httpdate::fmt_http_date(SystemTime::now());
                let auth_started = Instant::now();
                let auth = signature(
                    m,
                    pre,
                    put_meta_with_ctx(mime, &date, bucket, key, number, upload_id, hash_context),
                    token,
                    generation,
                )
                .await;
                if let Some(tel) = tel {
                    tel.add_upload_part_auth_time(auth_started.elapsed());
                }
                (date, auth?)
            };
            let mut url = base.clone();
            url.query_pairs_mut()
                .append_pair("partNumber", &number.to_string())
                .append_pair("uploadId", upload_id);
            let put_started = Instant::now();
            let result = cancellable(
                token,
                put_request_streaming(
                    &m.inner.engine.upload_client,
                    url,
                    mime,
                    &date,
                    &auth,
                    bytes.clone(),
                    Some(expected_md5),
                    hash_context,
                    rate.clone(),
                    on_progress.clone(),
                    tel,
                    Some(m.inner.engine.dns_pool.as_ref()),
                ),
            )
            .await;
            if let Some(tel) = tel {
                tel.add_upload_put_time(put_started.elapsed());
            }
            result
        }
        .await;
        match result {
            Ok(etag) => return Ok(etag),
            Err(e)
                if attempt < 4
                    && (matches!(e.code.as_str(), "NETWORK" | "TIMEOUT" | "RATE_LIMIT" | "SIGNATURE_EXPIRED")
                        || e.http_status.is_some_and(retryable_upload_status)) =>
            {
                if let Some(tel) = tel {
                    tel.inc_retry();
                    if let Some(st) = e.http_status {
                        tel.set_http_status(st);
                    }
                }
                let base_ms = if e.code == "RATE_LIMIT" || e.http_status == Some(429) { 800 } else { 400 };
                cancellable(token, async {
                    tokio::time::sleep(Duration::from_millis((base_ms * (1u64 << attempt)).min(4800))).await;
                    Ok(())
                })
                .await?;
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

struct UploadRate {
    bps: u64,
    next: Arc<tokio::sync::Mutex<tokio::time::Instant>>,
}
impl UploadRate {
    fn new(bps: u64) -> Self {
        Self {
            bps: bps.max(16 * 1024),
            next: Arc::new(tokio::sync::Mutex::new(tokio::time::Instant::now())),
        }
    }
}
#[cfg(test)]
async fn put_request(
    client: &reqwest::Client,
    url: reqwest::Url,
    mime: &str,
    date: &str,
    auth: &str,
    bytes: bytes::Bytes,
    hash_context: Option<&str>,
) -> Result<String> {
    put_request_limited(client, url, mime, date, auth, bytes, hash_context, None).await
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn put_request_limited(
    client: &reqwest::Client,
    url: reqwest::Url,
    mime: &str,
    date: &str,
    auth: &str,
    bytes: bytes::Bytes,
    hash_context: Option<&str>,
    rate: Option<Arc<UploadRate>>,
) -> Result<String> {
    put_request_streaming(
        client,
        url,
        mime,
        date,
        auth,
        bytes,
        None,
        hash_context,
        rate,
        None,
        None,
        None,
    )
    .await
}

fn build_upload_body(
    bytes: bytes::Bytes,
    rate: Option<Arc<UploadRate>>,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    wire_counter: &Arc<std::sync::atomic::AtomicU64>,
) -> reqwest::Body {
    let length = bytes.len();
    if rate.is_some() || on_progress.is_some() || length > STREAM_CHUNK_BYTES {
        let step = if rate.is_some() {
            64 * 1024
        } else {
            STREAM_CHUNK_BYTES
        };
        let wc = wire_counter.clone();
        let stream = futures_util::stream::unfold(
            (bytes, 0usize, rate, on_progress, 0usize, Instant::now()),
            move |(bytes, offset, rate, on_progress, mut reported, mut reported_at)| {
                let wc = wc.clone();
                async move {
                    if offset >= bytes.len() {
                        return None;
                    }
                    let end = (offset + step).min(bytes.len());
                    let delta = (end - offset) as u64;
                    if let Some(ref rate) = rate {
                        let mut next = rate.next.lock().await;
                        let now_inst = tokio::time::Instant::now();
                        if *next > now_inst {
                            tokio::time::sleep_until(*next).await;
                        }
                        let after = tokio::time::Instant::now();
                        let dt = Duration::from_secs_f64(delta as f64 / rate.bps.max(1) as f64);
                        // Token-bucket style advancement avoids Windows 15.6ms sleep overshoot capping throughput.
                        let floor = after.checked_sub(Duration::from_millis(50)).unwrap_or(after);
                        *next = (*next + dt).max(floor);
                    }
                    wc.fetch_add(delta, std::sync::atomic::Ordering::Relaxed);
                    if let Some(ref prog) = on_progress {
                        if end == bytes.len()
                            || end - reported >= 256 * 1024
                            || reported_at.elapsed() >= Duration::from_millis(120)
                        {
                            prog(end as u64);
                            reported = end;
                            reported_at = Instant::now();
                        }
                    }
                    Some((
                        Ok::<_, std::io::Error>(bytes.slice(offset..end)),
                        (bytes, end, rate, on_progress, reported, reported_at),
                    ))
                }
            },
        );
        reqwest::Body::wrap_stream(stream)
    } else {
        wire_counter.store(length as u64, std::sync::atomic::Ordering::Relaxed);
        reqwest::Body::from(bytes)
    }
}

#[allow(clippy::too_many_arguments)]
async fn put_std_part(
    client: &reqwest::Client,
    url: reqwest::Url,
    common_headers: &[(String, String)],
    signature: &str,
    bytes: bytes::Bytes,
    expected_md5: &str,
    rate: Option<Arc<UploadRate>>,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
    dns_pool: Option<&EdgeDnsPool>,
) -> Result<String> {
    let length = bytes.len();
    let base_timeout = (180 + (length as u64 / (1024 * 1024)) * 4).min(900);
    let timeout = base_timeout
        + rate
            .as_ref()
            .map(|r| 64 * length as u64 / r.bps.max(1))
            .unwrap_or(0);
    let wire_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let body = build_upload_body(bytes, rate, on_progress, &wire_counter);
    let host = url.host_str().map(str::to_owned);
    let started = Instant::now();
    let mut request = client
        .put(url)
        .header("authorization", signature)
        .header("content-type", "application/json")
        .header("content-length", length);
    for (k, v) in common_headers {
        if !is_skipped_std_header(k) {
            request = request.header(k.as_str(), v.as_str());
        }
    }
    let request = request.body(body).timeout(Duration::from_secs(timeout));
    // This client has no cookie store; cloud-account cookies are never sent to OSS/PDS.
    let response = request.send().await.map_err(net_err)?;
    let remote_ip = response.remote_addr().map(|sa| sa.ip());
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        if status == 429 || retryable_upload_status(status) {
            if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
                pool.record_error(h, ip);
            }
        }
        let code = match status {
            400 => {
                let lower = small_response(response).await?.to_ascii_lowercase();
                if [
                    "partnotsequential",
                    "contextcomparefailed",
                    "invalidpartorder",
                    "hash-ctx",
                    "hashctx",
                    "parallel_sha1_ctx",
                ]
                .iter()
                .any(|s| lower.contains(s))
                {
                    "PARALLEL_UNSUPPORTED"
                } else {
                    "SERVER"
                }
            }
            403 => "SIGNATURE_EXPIRED",
            404 => {
                let text = small_response(response).await?;
                let is_no_such_upload = parse_oss_error_code(&text)
                    .is_some_and(|c| c.eq_ignore_ascii_case("NoSuchUpload"))
                    || text.to_ascii_lowercase().contains("nosuchupload");
                if is_no_such_upload {
                    "NO_SUCH_UPLOAD"
                } else {
                    "SERVER"
                }
            }
            429 => "RATE_LIMIT",
            status if retryable_upload_status(status) => "NETWORK",
            _ => "SERVER",
        };
        let mut error = err(code, format!("标准上传分片返回 HTTP {status}"));
        error.http_status = Some(status);
        return Err(error);
    }
    let etag = response
        .headers()
        .get("etag")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.trim_matches('"').to_string());
    let text = small_response(response).await?;
    if text.to_ascii_lowercase().contains("<error") {
        if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
            pool.record_error(h, ip);
        }
        return Err(err("SERVER", "对象存储未接受标准上传分片"));
    }
    let etag = etag.ok_or_else(|| err("SERVER", "标准上传分片未返回 ETag"))?;
    if etag.len() != 32
        || !etag.bytes().all(|b| b.is_ascii_hexdigit())
        || !etag.eq_ignore_ascii_case(expected_md5)
    {
        if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
            pool.record_error(h, ip);
        }
        return Err(err(
            "CONTENT_MISMATCH",
            "上传分片 ETag 与本地 MD5 不一致，已停止完成上传",
        ));
    }
    if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
        pool.record_sample(h, ip, length as u64, started.elapsed());
    }
    if let Some(tel) = tel {
        tel.add_wire_bytes(wire_counter.load(std::sync::atomic::Ordering::Relaxed));
    }
    Ok(etag)
}

#[allow(clippy::too_many_arguments)]
async fn put_std_part_with_http_fallback(
    client: &reqwest::Client,
    raw_url: &str,
    allow_http: bool,
    common_headers: &[(String, String)],
    signature: &str,
    bytes: bytes::Bytes,
    expected_md5: &str,
    rate: Option<Arc<UploadRate>>,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
    dns_pool: Option<&EdgeDnsPool>,
) -> Result<String> {
    let url = validate_std_upload_url(raw_url, allow_http)?;
    let used_http = url.scheme() == "http";
    let is_loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
    let first = put_std_part(
        client,
        url,
        common_headers,
        signature,
        bytes.clone(),
        expected_md5,
        rate.clone(),
        on_progress.clone(),
        tel,
        dns_pool,
    )
    .await;
    match first {
        Ok(etag) => Ok(etag),
        Err(e)
            if allow_http
                && used_http
                && !is_loopback
                && matches!(e.code.as_str(), "NETWORK" | "TIMEOUT" | "CONTENT_MISMATCH") =>
        {
            let https_candidate = raw_url
                .strip_prefix("http://")
                .map(|rest| format!("https://{rest}"))
                .unwrap_or_else(|| raw_url.to_string());
            if let Ok(https_url) = validate_std_upload_url(&https_candidate, false) {
                if https_url.scheme() == "https" {
                    if let Some(progress) = &on_progress {
                        progress(0);
                    }
                    if let Some(tel) = tel {
                        tel.inc_retry();
                    }
                    return put_std_part(
                        client,
                        https_url,
                        common_headers,
                        signature,
                        bytes,
                        expected_md5,
                        rate,
                        on_progress,
                        tel,
                        dns_pool,
                    )
                    .await;
                }
            }
            Err(e)
        }
        Err(e) => Err(e),
    }
}

#[allow(clippy::too_many_arguments)]
async fn put_request_streaming(
    client: &reqwest::Client,
    url: reqwest::Url,
    mime: &str,
    date: &str,
    auth: &str,
    bytes: bytes::Bytes,
    expected_md5: Option<&str>,
    hash_context: Option<&str>,
    rate: Option<Arc<UploadRate>>,
    on_progress: Option<Arc<dyn Fn(u64) + Send + Sync>>,
    tel: Option<&RunTelemetry>,
    dns_pool: Option<&EdgeDnsPool>,
) -> Result<String> {
    let expected = match expected_md5 {
        Some(h) if h.len() == 32 => h.to_string(),
        _ => format!("{:x}", Md5::digest(&bytes)),
    };
    let length = bytes.len();
    let base_timeout = (180 + (length as u64 / (1024 * 1024)) * 4).min(900);
    let timeout = base_timeout
        + rate
            .as_ref()
            .map(|r| 64 * length as u64 / r.bps.max(1))
            .unwrap_or(0);
    let wire_counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let body = build_upload_body(bytes, rate, on_progress, &wire_counter);
    let host = url.host_str().map(str::to_owned);
    let started = Instant::now();
    let mut request = client
        .put(url)
        .header("authorization", auth)
        .header("content-type", mime)
        .header("content-length", length)
        .header("x-oss-date", date)
        .header("x-oss-user-agent", OSS_USER_AGENT)
        .body(body)
        .timeout(Duration::from_secs(timeout));
    if let Some(context) = hash_context {
        request = request.header("x-oss-hash-ctx", context);
    }
    // This client has no cookie store; cloud-account cookies are never sent to OSS.
    let response = request.send().await.map_err(net_err)?;
    let remote_ip = response.remote_addr().map(|sa| sa.ip());
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        if status == 429 || retryable_upload_status(status) {
            if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
                pool.record_error(h, ip);
            }
        }
        let code = match status {
            400 => {
                // Only a 400 needs the server's OSS protocol error to decide whether to use sequential uploads.
                let lower = small_response(response).await?.to_ascii_lowercase();
                if ["partnotsequential", "contextcomparefailed", "invalidpartorder", "hash-ctx", "hashctx"]
                    .iter().any(|s| lower.contains(s))
                    || (hash_context.is_some() && lower.contains("invalidargument"))
                {
                    "PARALLEL_UNSUPPORTED"
                } else {
                    "SERVER"
                }
            }
            403 => "SIGNATURE_EXPIRED",
            404 => {
                let text = small_response(response).await?;
                let is_no_such_upload = parse_oss_error_code(&text)
                    .is_some_and(|c| c.eq_ignore_ascii_case("NoSuchUpload"))
                    || text.to_ascii_lowercase().contains("nosuchupload");
                if is_no_such_upload {
                    "NO_SUCH_UPLOAD"
                } else {
                    "SERVER"
                }
            }
            429 => "RATE_LIMIT",
            status if retryable_upload_status(status) => "NETWORK",
            _ => "SERVER",
        };
        let mut error = err(code, format!("上传分片返回 HTTP {status}"));
        error.http_status = Some(status);
        return Err(error);
    }
    let etag = response
        .headers()
        .get("etag")
        .and_then(|h| h.to_str().ok())
        .map(|s| s.trim_matches('"').to_string());
    let text = small_response(response).await?;
    if text.to_ascii_lowercase().contains("<error") {
        if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
            pool.record_error(h, ip);
        }
        return Err(err("SERVER", "对象存储未接受上传分片"));
    }
    let etag = etag.ok_or_else(|| err("SERVER", "上传分片未返回 ETag"))?;
    if etag.len() != 32
        || !etag.bytes().all(|b| b.is_ascii_hexdigit())
        || !etag.eq_ignore_ascii_case(&expected)
    {
        if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
            pool.record_error(h, ip);
        }
        return Err(err(
            "CONTENT_MISMATCH",
            "上传分片 ETag 与本地 MD5 不一致，已停止完成上传",
        ));
    }
    if let (Some(pool), Some(h), Some(ip)) = (dns_pool, host.as_deref(), remote_ip) {
        pool.record_sample(h, ip, length as u64, started.elapsed());
    }
    if let Some(tel) = tel {
        tel.add_wire_bytes(wire_counter.load(std::sync::atomic::Ordering::Relaxed));
    }
    Ok(etag)
}
async fn destination_page(
    m: &TransferManager,
    parent: &str,
    page: i64,
    size: i64,
    token: &CancellationToken,
    generation: u64,
) -> Result<Value> {
    m.inner.core.ensure_session(generation)?;
    let result = cancellable(
        token,
        m.inner.core.call("fs.list", json!({"pdirFid":parent,"page":page,"size":size})),
    ).await?;
    m.inner.core.ensure_session(generation)?;
    Ok(result)
}

fn directory_page_is_complete(result: &Value, page: i64, size: i64) -> bool {
    let Some(total) = result["total"].as_i64().filter(|total| *total >= 0) else {
        return false;
    };
    let expected = total.saturating_sub((page - 1).saturating_mul(size)).clamp(0, size);
    result["list"].as_array().is_some_and(|list| list.len() == expected as usize)
}

async fn collect_destination_files(
    m: &TransferManager,
    parent: &str,
    filter_name: Option<&str>,
    token: &CancellationToken,
    generation: u64,
) -> Result<HashMap<String, Vec<Value>>> {
    use unicode_normalization::UnicodeNormalization;
    let normalized_filter = filter_name.map(|n| n.nfc().collect::<String>());
    let mut by_name: HashMap<String, Vec<Value>> = HashMap::new();
    let mut seen_fids: HashSet<String> = HashSet::new();
    let mut page_tails = HashSet::new();
    let mut page = 1i64;
    let mut size = DESTINATION_PAGE_SIZE;
    let mut result = destination_page(m, parent, page, size, token, generation).await?;
    if result["total"].as_i64().is_some_and(|total| total > 2 * DESTINATION_PAGE_SIZE) {
        // Keep the one-request path for small directories. Some upstream responses cap
        // large pages, so only adopt the larger size if its coverage matches the total.
        match destination_page(m, parent, page, LARGE_DESTINATION_PAGE_SIZE, token, generation).await {
            Ok(wide) if directory_page_is_complete(&wide, page, LARGE_DESTINATION_PAGE_SIZE) => {
                size = LARGE_DESTINATION_PAGE_SIZE;
                result = wide;
            }
            Ok(_) => {}
            Err(error) if error.code == "INVALID_ARG" || matches!(error.http_status, Some(400 | 413 | 422)) => {}
            Err(error) => return Err(error),
        }
    }
    loop {
        if size == LARGE_DESTINATION_PAGE_SIZE && !directory_page_is_complete(&result, page, size) {
            page = 1;
            size = DESTINATION_PAGE_SIZE;
            by_name.clear();
            seen_fids.clear();
            page_tails.clear();
            result = destination_page(m, parent, page, size, token, generation).await?;
            continue;
        }
        let list = result["list"]
            .as_array()
            .ok_or_else(|| err("SERVER", "目录列表格式无效"))?;
        let has_more = result["hasMore"].as_bool() == Some(true);
        if (has_more && list.len() < size as usize)
            || (result["total"].as_i64().is_some_and(|total| total >= 0)
                && !directory_page_is_complete(&result, page, size))
        {
            return Err(err("TASK_FAILED", "目标目录返回的列表不完整，暂时无法确认上传归属"));
        }
        if let Some(last_fid) = list.last().and_then(|item| item["fid"].as_str()) {
            if !last_fid.is_empty() && !page_tails.insert(last_fid.to_owned()) {
                return Err(err("TASK_FAILED", "目标目录重复返回同一页，暂时无法确认上传归属"));
            }
        }
        for item in list {
            if item["dir"].as_bool() == Some(true) {
                continue;
            }
            let Some(raw_name) = item["name"].as_str() else {
                continue;
            };
            let nfc_name = raw_name.nfc().collect::<String>();
            if normalized_filter
                .as_ref()
                .is_some_and(|target| target != &nfc_name)
            {
                continue;
            }
            let fid = item["fid"].as_str().unwrap_or("");
            if fid.is_empty() || seen_fids.insert(fid.to_owned()) {
                by_name.entry(nfc_name).or_default().push(item.clone());
            }
        }
        if !has_more {
            return Ok(by_name);
        }
        page = page.checked_add(1)
            .ok_or_else(|| err("TASK_FAILED", "目标目录超过服务端可表示的页数"))?;
        result = destination_page(m, parent, page, size, token, generation).await?;
    }
}

async fn matching(
    m: &TransferManager,
    parent: &str,
    name: &str,
    token: &CancellationToken,
    generation: u64,
) -> Result<Vec<Value>> {
    use unicode_normalization::UnicodeNormalization;
    let normalized = name.nfc().collect::<String>();
    let mut map = collect_destination_files(m, parent, Some(&normalized), token, generation).await?;
    Ok(map.remove(&normalized).unwrap_or_default())
}

async fn resolve_upload_baseline(
    m: &TransferManager,
    parent: &str,
    name: &str,
    token: &CancellationToken,
    generation: u64,
) -> Result<(Vec<Value>, u8)> {
    use unicode_normalization::UnicodeNormalization;
    let normalized = name.nfc().collect::<String>();
    if m.claim_fresh_upload_baseline(generation, parent, &normalized) {
        return Ok((Vec::new(), 1));
    }
    let bucket = m.inner.engine.upload_baseline_bucket(generation, parent).await;
    {
        let _guard = bucket.lock.lock().await;
        let mut slot = bucket.entry.lock().await;
        let valid = slot
            .as_ref()
            .is_some_and(|entry| entry.fetched_at.elapsed() < UPLOAD_BASELINE_CACHE_TTL);
        if valid {
            let entry = slot.as_mut().unwrap();
            if !entry.claimed.contains(&normalized) {
                entry.claimed.insert(normalized.clone());
                return Ok((entry.by_name.get(&normalized).cloned().unwrap_or_default(), 2));
            }
        } else {
            let by_name =
                Box::pin(collect_destination_files(m, parent, None, token, generation)).await?;
            let result = by_name.get(&normalized).cloned().unwrap_or_default();
            let mut claimed = HashSet::new();
            claimed.insert(normalized);
            *slot = Some(UploadDirBaselineEntry {
                fetched_at: Instant::now(),
                by_name,
                claimed,
            });
            return Ok((result, 0));
        }
    }
    Box::pin(matching(m, parent, name, token, generation))
        .await
        .map(|items| (items, 0))
}

fn verified_upload_item_size(item: &Value) -> Option<u64> {
    if item.get("sizeKnown").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let size = item.get("size").and_then(Value::as_u64)?;
    if size == 0 && item.get("sizeKnown").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    Some(size)
}

fn matches_upload_candidate(
    item: &Value,
    expected_parent: Option<&str>,
    checkpoint: &Checkpoint,
) -> bool {
    if item.get("dir").and_then(Value::as_bool) == Some(true)
        || item.get("file").and_then(Value::as_bool) == Some(false)
    {
        return false;
    }
    let actual_fid = item
        .get("fid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    if actual_fid.is_none() {
        return false;
    }
    if checkpoint
        .returned_fid
        .as_deref()
        .filter(|s| !s.is_empty())
        .is_some_and(|expected_fid| actual_fid != Some(expected_fid))
    {
        return false;
    }
    if verified_upload_item_size(item) != Some(checkpoint.size) {
        return false;
    }
    if let Some(expected_parent) = expected_parent.filter(|s| !s.is_empty()) {
        let actual_parent = item
            .get("pdirFid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("pdir_fid")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            });
        if actual_parent.is_some_and(|actual| actual != expected_parent) {
            return false;
        }
    }
    true
}

fn select_changed_items_in_parent<'a>(
    files: &'a [Value],
    expected_parent: Option<&str>,
    checkpoint: &Checkpoint,
) -> Vec<&'a Value> {
    files
        .iter()
        .filter(|item| {
            matches_upload_candidate(item, expected_parent, checkpoint)
                && checkpoint
                    .baseline
                    .as_deref()
                    .unwrap_or(&[])
                    .iter()
                    .find(|old| old["fid"] == item["fid"])
                    .is_none_or(|old| {
                        old["size"] != item["size"]
                            || item["updatedAt"].as_u64().unwrap_or(0)
                                > old["updatedAt"].as_u64().unwrap_or(0)
                    })
        })
        .collect()
}

#[cfg(test)]
fn select_changed_items<'a>(files: &'a [Value], checkpoint: &Checkpoint) -> Vec<&'a Value> {
    select_changed_items_in_parent(files, None, checkpoint)
}

#[allow(clippy::too_many_arguments)]
async fn confirm_with_timeout(
    m: &TransferManager,
    id: &str,
    parent: &str,
    name: &str,
    checkpoint: &Checkpoint,
    require_digest: bool,
    timeout: Duration,
    token: &CancellationToken,
    generation: u64,
) -> Result<()> {
    // Fast path (P2): if pre/finish already returned the exact fid, verify via a single fs.info call
    // instead of walking the destination directory.
    if let Some(fid) = checkpoint.returned_fid.as_deref().filter(|s| !s.is_empty()) {
        m.inner.core.ensure_session(generation)?;
        if let Ok(item) = cancellable(
            token,
            m.inner.core.call(
                "fs.info",
                json!({ "fid": fid, "_expectedSessionGeneration": generation }),
            ),
        )
        .await
        {
            m.inner.core.ensure_session(generation)?;
            if matches_upload_candidate(&item, Some(parent), checkpoint)
                && verified_result(&item, checkpoint, require_digest)?
            {
                m.update(id, |t| t.fid = Some(fid.to_string()), false)?;
                return Ok(());
            }
        }
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        check(token)?;
        let files = tokio::time::timeout_at(deadline, matching(m, parent, name, token, generation))
            .await
            .map_err(|_| {
                err(
                    "TASK_FAILED",
                    "确认上传结果超时；重试只核对结果，不重复上传",
                )
            })??;
        let changed = select_changed_items_in_parent(&files, Some(parent), checkpoint);
        if changed.len() == 1 && verified_result(changed[0], checkpoint, require_digest)? {
            let fid = changed[0]["fid"]
                .as_str()
                .ok_or_else(|| err("TASK_FAILED", "上传结果缺少fid"))?
                .to_string();
            m.update(id, |t| t.fid = Some(fid), false)?;
            return Ok(());
        }
        if changed.len() > 1 {
            return Err(err("CONFLICT", "出现多个同名上传结果，请核对归属"));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(err(
                "TASK_FAILED",
                "服务端已接收上传，但尚未确认文件大小；重试只核对结果，不重复上传",
            ));
        }
        cancellable(token, async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            Ok(())
        })
        .await?;
    }
}

fn verified_result(item: &Value, checkpoint: &Checkpoint, require_digest: bool) -> Result<bool> {
    let mut verified = false;
    for (field, expected) in [("md5", &checkpoint.md5), ("sha1", &checkpoint.sha1)] {
        if let Some(actual) = item[field].as_str().filter(|s| !s.is_empty()) {
            if expected.is_empty() || !actual.eq_ignore_ascii_case(expected) {
                return Err(err(
                    "CONTENT_MISMATCH",
                    "云端上传结果摘要与本地文件不一致，已保留待核对记录",
                ));
            }
            verified = true;
        }
    }
    Ok(verified || !require_digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::Sha1;
    use std::io::{Read, Write};

    #[tokio::test]
    async fn sibling_abort_preserves_the_first_upload_failure() {
        for root in ["PARALLEL_UNSUPPORTED", "NO_SPACE", "NETWORK"] {
            let stop = CancellationToken::new();
            let result = part_window(vec![1,2,3],2,&stop,|n| {
                let sibling = stop.clone();
                async move {
                    if n == 1 {return Err(err(root, "first"));}
                    assert_eq!(n,2);
                    sibling.cancelled().await;
                    Err(err("ABORTED","sibling"))
                }
            },|_,_,_| Ok(())).await;
            assert_eq!(result.unwrap_err().code, root);
        }
    }

    #[tokio::test]
    async fn single_part_prediction_reuses_the_full_digest_and_empty_files_keep_no_parts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("short.bin");
        for bytes in [b"".as_slice(), b"short transfer".as_slice()] {
            std::fs::write(&path, bytes).unwrap();
            let stamp = FileStamp::from(&std::fs::metadata(&path).unwrap()).unwrap();
            let inspected = inspect(&path, &stamp, Some(OBSERVED_PART_BYTES), &CancellationToken::new()).await.unwrap();
            assert_eq!(inspected.md5, format!("{:x}", Md5::digest(bytes)));
            assert_eq!(inspected.sha1, format!("{:x}", Sha1::digest(bytes)));
            assert_eq!(inspected.part_md5.get(&1), (!bytes.is_empty()).then_some(&inspected.md5));
            assert!(inspected.contexts.is_empty());
        }
    }

    #[test]
    fn ambiguous_upload_http_failure_keeps_remote_checkpoint() {
        for status in [408, 425, 429, 500, 502, 503, 504] {
            let mut error = err("SERVER", "injected response");
            error.http_status = Some(status);
            assert!(!is_definitive_rejection(&error), "{status}");
        }
        let mut rejected = err("INVALID_ARG", "injected response");
        rejected.http_status = Some(422);
        assert!(is_definitive_rejection(&rejected));
    }

    #[tokio::test]
    async fn prefix_inspection_and_saved_part_replay_bind_to_actual_source_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source.bin");
        let bytes: Vec<_> = (0..131_083).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let stamp = FileStamp::from(&std::fs::metadata(&path).unwrap()).unwrap();
        let token = CancellationToken::new();
        let result = inspect(&path, &stamp, Some(65536), &token).await.unwrap();
        assert_eq!(result.md5, format!("{:x}", Md5::digest(&bytes)));
        assert_eq!(result.sha1, format!("{:x}", Sha1::digest(&bytes)));
        assert_eq!(result.contexts.keys().copied().collect::<Vec<_>>(), [2, 3]);
        let decoded: Value =
            serde_json::from_slice(&STANDARD.decode(&result.contexts[&3]).unwrap()).unwrap();
        assert_eq!(decoded["Nl"], (131072u64 * 8).to_string());
        assert_eq!(
            read_part(&path, &stamp, 65536, 3, &result.part_md5[&3], &token)
                .await
                .unwrap()
                .as_ref(),
            &bytes[131072..]
        );
        let original_modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        let mut changed = bytes;
        changed[0] ^= 1;
        std::fs::write(&path, &changed).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(original_modified))
            .unwrap();
        assert_eq!(
            FileStamp::from(&std::fs::metadata(&path).unwrap())
                .unwrap()
                .modified,
            stamp.modified
        );
        assert_eq!(
            read_part(&path, &stamp, 65536, 1, &result.part_md5[&1], &token)
                .await
                .unwrap_err()
                .code,
            "CONFLICT"
        );
        token.cancel();
        assert_eq!(
            inspect(&path, &stamp, Some(65536), &token)
                .await
                .err()
                .unwrap()
                .code,
            "ABORTED"
        );
    }

    fn fixture(
        status: &str,
        body: &str,
        etag: Option<&str>,
    ) -> (reqwest::Url, std::thread::JoinHandle<Vec<u8>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = reqwest::Url::parse(&format!("http://{}/part", listener.local_addr().unwrap()))
            .unwrap();
        let reply = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{}Connection: close\r\n\r\n{body}",
            body.len(),
            etag.map(|s| format!("ETag: \"{s}\"\r\n"))
                .unwrap_or_default()
        );
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buffer = [0; 4096];
            loop {
                let size = socket.read(&mut buffer).unwrap();
                if size == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..size]);
                if let Some(end) = bytes.windows(4).position(|s| s == b"\r\n\r\n") {
                    let header = String::from_utf8_lossy(&bytes[..end]).to_ascii_lowercase();
                    let length = header
                        .lines()
                        .find_map(|s| s.strip_prefix("content-length: "))
                        .unwrap()
                        .parse::<usize>()
                        .unwrap();
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            socket.write_all(reply.as_bytes()).unwrap();
            bytes
        });
        (url, handle)
    }

    #[tokio::test]
    async fn prefetched_signing_error_uses_part_retry_budget_before_any_put() {
        let profile = tempfile::tempdir().unwrap();
        let (manager, _) = crate::manager::fixture(profile.path());
        let tel = RunTelemetry::new(1, 1, false);
        let pre = json!({});
        let next_error = required(&pre, "task_id").unwrap_err();
        let mut signing_error = err("SERVER", "模拟签名服务返回非 JSON 错误");
        signing_error.http_status = Some(503);
        let result = put_part(
            &manager,
            &pre,
            &reqwest::Url::parse("http://127.0.0.1:1/unused").unwrap(),
            "application/octet-stream",
            "bucket",
            "key",
            "upload",
            1,
            bytes::Bytes::from_static(b"test"),
            "098f6bcd4621d373cade4e832627b4f6",
            None,
            Some(("fixture-date".into(), Err(signing_error))),
            &CancellationToken::new(),
            manager.inner.core.session_generation(),
            None,
            None,
            Some(&tel),
        )
        .await
        .unwrap_err();
        assert_eq!(result.code, next_error.code);
        assert_eq!(tel.to_sample("upload", "error", Some(result.code.as_str()))["partRetries"], 1);
    }

    #[tokio::test]
    async fn actual_http_put_carries_prefix_without_cookies_and_rejects_bad_etag() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let payload = bytes::Bytes::from_static(b"fixture-upload-bytes");
        let md5 = format!("{:x}", Md5::digest(&payload));
        let (url, handle) = fixture("200 OK", "", Some(&md5));
        assert_eq!(
            put_request(
                &client,
                url,
                "application/octet-stream",
                "date",
                "fixture-auth",
                payload.clone(),
                Some("Y3R4")
            )
            .await
            .unwrap(),
            md5
        );
        let request = String::from_utf8(handle.join().unwrap())
            .unwrap()
            .to_ascii_lowercase();
        assert!(request.contains("x-oss-hash-ctx: y3r4\r\n"));
        assert!(!request.contains("cookie:"));
        assert!(request.ends_with("fixture-upload-bytes"));
        let (url, handle) = fixture("200 OK", "", Some(&md5.to_ascii_uppercase()));
        assert_eq!(
            put_request(
                &client,
                url,
                "application/octet-stream",
                "date",
                "fixture-auth",
                payload.clone(),
                None
            )
            .await
            .unwrap(),
            md5.to_ascii_uppercase()
        );
        handle.join().unwrap();
        let (url, handle) = fixture("200 OK", "", Some("00000000000000000000000000000000"));
        assert_eq!(
            put_request(
                &client,
                url,
                "application/octet-stream",
                "date",
                "fixture-auth",
                payload.clone(),
                None
            )
            .await
            .unwrap_err()
            .code,
            "CONTENT_MISMATCH"
        );
        handle.join().unwrap();
        let (url, handle) = fixture(
            "400 Bad Request",
            "<Error><Code>ContextCompareFailed</Code></Error>",
            None,
        );
        assert_eq!(
            put_request(
                &client,
                url,
                "application/octet-stream",
                "date",
                "fixture-auth",
                payload,
                Some("Y3R4")
            )
            .await
            .unwrap_err()
            .code,
            "PARALLEL_UNSUPPORTED"
        );
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn retryable_put_http_status_does_not_wait_for_the_error_body() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        for status in [425, 503] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/part", listener.local_addr().unwrap()).parse().unwrap();
            let server = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\nfixture") {
                    assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
                }
                let header = format!("HTTP/1.1 {status} Retry\r\nContent-Length: 64\r\nConnection: close\r\n\r\n");
                stream.write_all(header.as_bytes()).await.unwrap();
                std::future::pending::<()>().await;
            });

            let result = tokio::time::timeout(
                Duration::from_secs(2),
                put_request(&client, url, "application/octet-stream", "date", "fixture-auth",
                    bytes::Bytes::from_static(b"fixture"), None),
            ).await;
            server.abort();
            let error = result.expect("retryable status is sufficient without the error body").unwrap_err();
            assert_eq!(error.http_status, Some(status));
            assert_eq!(error.code, "NETWORK");
        }
    }

    #[test]
    fn completion_errors_and_cloud_digest_mismatches_cannot_finish_a_task() {
        assert!(validate_completion(
            "<CompleteMultipartUploadResult><ETag>a</ETag></CompleteMultipartUploadResult>"
        )
        .is_ok());
        assert!(validate_completion(r#"{"code":0,"data":{}}"#).is_ok());
        for value in [
            "",
            "<Error><Code>InvalidPart</Code></Error>",
            r#"{"code":500}"#,
            r#"{"success":false}"#,
            "<html>bad gateway</html>",
        ] {
            assert!(validate_completion(value).is_err(), "{value}");
        }
        let cp = Checkpoint {
            md5: "aa".into(),
            sha1: "bb".into(),
            ..Checkpoint::default()
        };
        assert!(verified_result(&json!({"md5":"aa"}), &cp, true).unwrap());
        assert!(!verified_result(&json!({}), &cp, true).unwrap());
        assert!(verified_result(&json!({}), &cp, false).unwrap());
        assert_eq!(
            verified_result(&json!({"md5":"cc"}), &cp, false)
                .unwrap_err()
                .code,
            "CONTENT_MISMATCH"
        );
    }
    #[tokio::test]
    async fn bandwidth_limit_applies_to_the_actual_http_request_body() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let bytes = bytes::Bytes::from(vec![9u8; 128 * 1024]);
        let digest = format!("{:x}", Md5::digest(&bytes));
        let (url, server) = fixture("200 OK", "", Some(&digest));
        let start = std::time::Instant::now();
        let tag = put_request_limited(
            &client,
            url,
            "application/octet-stream",
            "date",
            "test",
            bytes.clone(),
            None,
            Some(std::sync::Arc::new(UploadRate::new(512 * 1024))),
        )
        .await
        .unwrap();
        assert_eq!(tag, digest);
        assert!(
            start.elapsed() >= Duration::from_millis(100),
            "second chunk must wait for its bandwidth reservation"
        );
        let request = server.join().unwrap();
        assert!(request.ends_with(&bytes));
    }

    #[tokio::test]
    async fn resolve_upload_baseline_uses_fresh_dir_and_ttl_cache() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, _) = crate::manager::fixture(dir.path());
        let token = CancellationToken::new();
        let gen = manager.bound_generation().unwrap();

        let mut fresh = HashSet::new();
        fresh.insert("fresh-dir".to_string());
        manager.register_fresh_upload_dirs(gen, &fresh);
        // Should return empty baseline without hitting network (which is unconfigured in fixture).
        let (b1, m1) = resolve_upload_baseline(&manager, "fresh-dir", "alpha.txt", &token, gen)
            .await
            .unwrap();
        assert!(b1.is_empty());
        assert_eq!(m1, 1);

        // Pre-populate TTL baseline bucket for an existing directory and verify 2 distinct files hit cache once
        // while a repeat of the same filename marks claimed and bypasses stale cache.
        let bucket = manager.inner.engine.upload_baseline_bucket(gen, "existing-dir").await;
        {
            let mut slot = bucket.entry.lock().await;
            let mut by_name = HashMap::new();
            by_name.insert("a.txt".to_string(), vec![json!({"fid": "old-a", "size": 5})]);
            by_name.insert("b.txt".to_string(), vec![]);
            *slot = Some(UploadDirBaselineEntry {
                fetched_at: Instant::now(),
                by_name,
                claimed: HashSet::new(),
            });
        }
        let (res_a, ma) = resolve_upload_baseline(&manager, "existing-dir", "a.txt", &token, gen)
            .await
            .unwrap();
        assert_eq!(res_a.len(), 1);
        assert_eq!(res_a[0]["fid"], "old-a");
        assert_eq!(ma, 2);
        let (res_b, mb) = resolve_upload_baseline(&manager, "existing-dir", "b.txt", &token, gen)
            .await
            .unwrap();
        assert!(res_b.is_empty());
        assert_eq!(mb, 2);
        // Second call for a.txt should bypass cache and call matching() -> fails in offline fixture with NO_COOKIE/NETWORK rather than returning stale cache.
        let repeat_a = resolve_upload_baseline(&manager, "existing-dir", "a.txt", &token, gen).await;
        assert!(repeat_a.is_err());
    }

    #[test]
    fn transient_recovery_error_classification_and_oss_code_parse() {
        let mut e504 = err("SERVER", "timeout");
        e504.http_status = Some(504);
        assert!(is_transient_recovery_error(&e504));
        assert!(is_transient_recovery_error(&err("NETWORK", "reset")));
        let mut e422 = err("INVALID_ARG", "bad");
        e422.http_status = Some(422);
        assert!(!is_transient_recovery_error(&e422));
        assert_eq!(
            parse_oss_error_code("<Error><Code>NoSuchUpload</Code></Error>").as_deref(),
            Some("NoSuchUpload")
        );
    }

    #[test]
    fn small_single_part_uploads_persist_durable_mutating_phases_g13() {
        // Pre-mutation empty phase on <4 MiB file can stay in memory.
        let small_initial = Checkpoint {
            size: 512 * 1024,
            ..Default::default()
        };
        assert!(!should_write_checkpoint_sidecar(&small_initial));

        // G13: Every mutating/commit-sensitive phase MUST write durably to disk even for <4 MiB files.
        for phase in [
            "pre_started",
            "pre_prepared",
            "prepared",
            "hash_started",
            "parts",
            "complete_started",
            "completed",
            "finish_started",
            "result",
        ] {
            let cp = Checkpoint {
                size: 512 * 1024,
                phase: phase.into(),
                ..Default::default()
            };
            assert!(
                should_write_checkpoint_sidecar(&cp),
                "small upload phase {phase} must write durable sidecar"
            );
        }

        // Once pre-registration exists, sidecar persistence is also required.
        let with_pre = Checkpoint {
            size: 1024,
            pre: Some(json!({"task_id": "t-1"})),
            ..Default::default()
        };
        assert!(should_write_checkpoint_sidecar(&with_pre));

        let large = Checkpoint {
            size: SMALL_CHECKPOINT_DISK_SKIP_BYTES,
            ..Default::default()
        };
        assert!(should_write_checkpoint_sidecar(&large));
    }

    #[test]
    fn g21_predicted_std_part_size_and_legacy_fallback_restore() {
        // 32–64 MiB fresh uploads predict 8 MiB matching choose_std_part_size (avoids double-hash).
        let size_40m = 40 * 1024 * 1024;
        assert_eq!(choose_std_part_size(size_40m, OBSERVED_PART_BYTES), 8 * 1024 * 1024);
        assert_eq!(
            choose_std_part_size(32 * 1024 * 1024, OBSERVED_PART_BYTES),
            8 * 1024 * 1024
        );
        assert_eq!(
            choose_std_part_size(16 * 1024 * 1024, OBSERVED_PART_BYTES),
            OBSERVED_PART_BYTES
        );

        // FallbackToLegacy restores original server part_size rather than keeping upgraded 8/16 MiB.
        let cp_with_legacy = Checkpoint {
            part_size: 8 * 1024 * 1024,
            legacy_part_size: OBSERVED_PART_BYTES,
            ..Default::default()
        };
        assert_eq!(
            resolve_legacy_fallback_part_size(&cp_with_legacy, &json!({})),
            OBSERVED_PART_BYTES
        );

        let cp_from_pre = Checkpoint {
            part_size: 16 * 1024 * 1024,
            legacy_part_size: 0,
            ..Default::default()
        };
        assert_eq!(
            resolve_legacy_fallback_part_size(&cp_from_pre, &json!({"part_size": 4 * 1024 * 1024})),
            4 * 1024 * 1024
        );
        assert_eq!(
            resolve_legacy_fallback_part_size(&cp_from_pre, &json!({})),
            OBSERVED_PART_BYTES
        );
    }

    #[test]
    fn g14_std_single_part_resume_routing_and_expired_reset() {
        let pre_with_uid = json!({
            "task_id": "remote-t1",
            "upload_id": "uid-123",
            "upload_urls": [{
                "part_number": 1,
                "upload_url": "https://up-oss.quark.cn/part1",
                "signature_info": { "signature": "OSS sig-1" }
            }]
        });
        let pre_without_uid = json!({
            "task_id": "remote-t2",
            "upload_urls": [{
                "part_number": 1,
                "upload_url": "https://up-oss.quark.cn/part1-nouid",
                "signature_info": { "signature": "OSS sig-2" }
            }]
        });

        let cp_std = Checkpoint {
            std_mode: true,
            phase: "parts".into(),
            size: 1024,
            ..Default::default()
        };

        // Resumed std single_part WITH upload_id must stay on single_part path and forward upload_id
        let (signed_with_uid, uid) =
            resumed_std_single_part(&cp_std, &pre_with_uid, 1024).expect("must route single_part");
        assert_eq!(signed_with_uid.raw_url, "https://up-oss.quark.cn/part1");
        assert_eq!(uid.as_deref(), Some("uid-123"));

        // Resumed std single_part WITHOUT upload_id also routes to single_part with upload_id=None
        let (signed_no_uid, no_uid) =
            resumed_std_single_part(&cp_std, &pre_without_uid, 1024).expect("must route single_part");
        assert_eq!(signed_no_uid.raw_url, "https://up-oss.quark.cn/part1-nouid");
        assert_eq!(no_uid, None);

        // Files larger than STD_SINGLE_PART_MAX_BYTES must NOT route to single_part
        assert!(resumed_std_single_part(&cp_std, &pre_with_uid, STD_SINGLE_PART_MAX_BYTES + 1).is_none());

        // SIGNATURE_EXPIRED without upload_id resets pre/phase/std_mode when no parts committed
        let mut expiring = Checkpoint {
            std_mode: true,
            phase: "parts".into(),
            pre: Some(pre_without_uid.clone()),
            ..Default::default()
        };
        assert!(reset_expired_std_single_checkpoint(&mut expiring));
        assert!(expiring.pre.is_none());
        assert!(expiring.phase.is_empty());
        assert!(!expiring.std_mode);

        // Never reset if a part was already committed
        let mut committed = Checkpoint {
            std_mode: true,
            phase: "completed".into(),
            pre: Some(pre_without_uid),
            ..Default::default()
        };
        committed.parts.insert(1, "etag-1".into());
        assert!(!reset_expired_std_single_checkpoint(&mut committed));
        assert!(committed.pre.is_some());
    }

    #[test]
    fn validate_part_size_accepts_large_quark_parts_up_to_256_mib() {
        for ok_size in [
            65_536_u64,
            102_400,
            4 * 1024 * 1024,
            20 * 1024 * 1024, // Observed on ~3 GiB Quark uploads
            64 * 1024 * 1024,
            256 * 1024 * 1024,
        ] {
            assert_eq!(validate_part_size(ok_size).unwrap(), ok_size);
        }
        for bad_size in [
            0_u64,
            64,
            65_535,
            20 * 1024 * 1024 + 1,
            256 * 1024 * 1024 + 64,
        ] {
            assert_eq!(validate_part_size(bad_size).unwrap_err().code, "SERVER");
        }
    }

    #[test]
    fn checkpoint_invariants_allow_pre_prepared_before_deferred_digest() {
        let mut cp = Checkpoint {
            baseline: Some(Vec::new()),
            pre: Some(json!({"task_id": "t1"})),
            phase: "pre_prepared".into(),
            part_size: 20 * 1024 * 1024,
            ..Default::default()
        };
        assert!(checkpoint_invariants_valid(&cp));
        for phase in ["prepared", "parts", "completed"] {
            cp.phase = phase.into();
            assert!(!checkpoint_invariants_valid(&cp), "phase {phase} requires digest");
        }
        cp.phase = "pre_prepared".into();
        cp.baseline = None;
        assert!(!checkpoint_invariants_valid(&cp));
        cp.baseline = Some(Vec::new());
        cp.pre = None;
        assert!(!checkpoint_invariants_valid(&cp));
    }

    #[test]
    fn select_changed_items_rejects_different_fid_with_same_name_and_size() {
        let cp = Checkpoint {
            size: 1024,
            returned_fid: Some("fid-expected".into()),
            ..Checkpoint::default()
        };
        let files = vec![
            json!({ "fid": "fid-imposter", "name": "dup.bin", "size": 1024 }),
            json!({ "fid": "fid-expected", "name": "dup.bin", "size": 1024 }),
        ];
        let matched = select_changed_items(&files, &cp);
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0]["fid"], "fid-expected");

        let only_imposter = vec![json!({ "fid": "fid-imposter", "name": "dup.bin", "size": 1024 })];
        assert!(select_changed_items(&only_imposter, &cp).is_empty());
    }

    #[test]
    fn safe_upload_concurrency_respects_all_caps_and_oss_ceiling() {
        let part_4m = 4 * 1024 * 1024;
        // Anti-bloat M5.1 default: omitted setting or legacy default (4) maps to c=3.
        assert_eq!(compute_upload_concurrency(true, false, None, 12, part_4m), DEFAULT_SAFE_UPLOAD_CONCURRENCY);
        assert_eq!(compute_upload_concurrency(true, false, Some(4), 3, part_4m), 3);
        assert_eq!(compute_upload_concurrency(true, false, Some(4), 4, part_4m), 3);
        assert_eq!(compute_upload_concurrency(true, false, Some(4), 6, part_4m), 3);
        // Explicit user opt-in >= 5 is respected up to MAX_SAFE_UPLOAD_CONCURRENCY (6).
        assert_eq!(compute_upload_concurrency(true, false, Some(5), 6, part_4m), 5);
        assert_eq!(compute_upload_concurrency(true, false, Some(6), 6, part_4m), 6);
        // High local/server settings are capped at MAX_SAFE_UPLOAD_CONCURRENCY (6) to prevent OSS collapse.
        assert_eq!(
            compute_upload_concurrency(true, false, Some(12), 16, part_4m),
            MAX_SAFE_UPLOAD_CONCURRENCY
        );
        assert_eq!(
            compute_upload_concurrency(true, false, Some(16), 12, part_4m),
            MAX_SAFE_UPLOAD_CONCURRENCY
        );
        assert_eq!(
            compute_upload_concurrency(true, false, Some(u64::MAX), u64::MAX, part_4m),
            MAX_SAFE_UPLOAD_CONCURRENCY
        );
        // Respects local_cap, server_cap, and zero floors.
        assert_eq!(compute_upload_concurrency(true, false, Some(2), 12, part_4m), 2);
        assert_eq!(compute_upload_concurrency(true, false, Some(0), 6, part_4m), 1);
        assert_eq!(compute_upload_concurrency(true, false, Some(12), 3, part_4m), 3);
        assert_eq!(compute_upload_concurrency(true, false, Some(6), 0, part_4m), 1);
        // Respects 256 MiB per-task memory cap for large part sizes.
        assert_eq!(
            compute_upload_concurrency(true, false, Some(6), 6, 64 * 1024 * 1024),
            4
        );
        assert_eq!(
            compute_upload_concurrency(true, false, Some(6), 6, 128 * 1024 * 1024),
            2
        );
        assert_eq!(
            compute_upload_concurrency(true, false, Some(6), 6, 256 * 1024 * 1024),
            1
        );
        // Sequential modes always force concurrency = 1.
        assert_eq!(compute_upload_concurrency(false, false, Some(6), 6, part_4m), 1);
        assert_eq!(compute_upload_concurrency(true, true, Some(6), 6, part_4m), 1);
        // Adaptive high-uplink promotion only scales on > 15 MiB/s with 0 retries and respects caps.
        assert_eq!(
            maybe_promote_high_uplink_concurrency(3, 12.0 * 1024.0 * 1024.0, 0, 6, part_4m),
            3
        );
        assert_eq!(
            maybe_promote_high_uplink_concurrency(3, 20.0 * 1024.0 * 1024.0, 1, 6, part_4m),
            3
        );
        assert_eq!(
            maybe_promote_high_uplink_concurrency(3, 20.0 * 1024.0 * 1024.0, 0, 6, part_4m),
            4
        );
        assert_eq!(
            maybe_promote_high_uplink_concurrency(5, 30.0 * 1024.0 * 1024.0, 0, 6, part_4m),
            6
        );
        assert_eq!(
            maybe_promote_high_uplink_concurrency(6, 30.0 * 1024.0 * 1024.0, 0, 6, part_4m),
            MAX_SAFE_UPLOAD_CONCURRENCY
        );
        assert_eq!(
            maybe_promote_high_uplink_concurrency(3, 30.0 * 1024.0 * 1024.0, 0, 3, part_4m),
            3
        );
        // Lookahead window and in-flight RPC bounds scale safely.
        assert_eq!(prefetch_lookahead_window(1), 2);
        assert_eq!(prefetch_lookahead_window(2), 4);
        assert_eq!(prefetch_lookahead_window(3), 6);
        assert_eq!(prefetch_lookahead_window(6), 6);
        assert_eq!(prefetch_max_inflight(1), 2);
        assert_eq!(prefetch_max_inflight(2), 2);
        assert_eq!(prefetch_max_inflight(3), 3);
        assert_eq!(prefetch_max_inflight(6), 3);
    }

    #[tokio::test]
    async fn lookahead_prefetcher_presigns_upcoming_parts_in_order_without_duplicate_rpcs() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let token = CancellationToken::new();
        let signed_parts = Arc::new(Mutex::new(Vec::<u64>::new()));
        let rpc_counts = Arc::new(Mutex::new(HashMap::<u64, usize>::new()));
        let active_inflight = Arc::new(AtomicUsize::new(0));
        let peak_inflight = Arc::new(AtomicUsize::new(0));
        let completed_notify = Arc::new(tokio::sync::Notify::new());

        let pending: Vec<u64> = (1..=10).collect();
        let prefetcher = PartAuthPrefetcher::spawn_with_signer(
            pending.clone(),
            2, // lookahead = 4, max_inflight = 2
            PREFETCH_AUTH_MAX_AGE,
            &token,
            {
                let signed_parts = signed_parts.clone();
                let rpc_counts = rpc_counts.clone();
                let active_inflight = active_inflight.clone();
                let peak_inflight = peak_inflight.clone();
                let completed_notify = completed_notify.clone();
                move |number, _tok| {
                    let signed_parts = signed_parts.clone();
                    let rpc_counts = rpc_counts.clone();
                    let active_inflight = active_inflight.clone();
                    let peak_inflight = peak_inflight.clone();
                    let completed_notify = completed_notify.clone();
                    async move {
                        let cur = active_inflight.fetch_add(1, Ordering::SeqCst) + 1;
                        peak_inflight.fetch_max(cur, Ordering::SeqCst);
                        tokio::time::sleep(Duration::from_millis(5)).await;
                        active_inflight.fetch_sub(1, Ordering::SeqCst);
                        {
                            let mut counts = rpc_counts.lock().unwrap();
                            *counts.entry(number).or_insert(0) += 1;
                            signed_parts.lock().unwrap().push(number);
                        }
                        completed_notify.notify_waiters();
                        PrefetchedAuth {
                            date: format!("date-{number}"),
                            auth: Ok(format!("auth-{number}")),
                            fetched_at: Instant::now(),
                        }
                    }
                }
            },
        );
        let handle = prefetcher.handle();

        // Wait until the bounded initial lookahead window (4) is pre-signed before any take().
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if signed_parts.lock().unwrap().len() >= 4 {
                    break;
                }
                completed_notify.notified().await;
            }
        })
        .await
        .expect("initial lookahead window should complete promptly");
        tokio::time::sleep(Duration::from_millis(20)).await;
        {
            let mut initial = signed_parts.lock().unwrap().clone();
            initial.sort_unstable();
            assert_eq!(
                initial,
                vec![1, 2, 3, 4],
                "prefetcher must fill only the bounded lookahead window in order"
            );
        }
        assert!(
            peak_inflight.load(Ordering::SeqCst) <= 2,
            "in-flight /upload/auth RPCs must stay within max_inflight"
        );

        let fallback_calls = Arc::new(AtomicUsize::new(0));
        for number in 1..=10u64 {
            let fc = fallback_calls.clone();
            let (date, auth_res) = resolve_part_auth(Some(&handle), number, &token, move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async move { (format!("fallback-date-{number}"), Ok(format!("fallback-{number}"))) }
            })
            .await
            .unwrap();
            assert_eq!(date, format!("date-{number}"));
            assert_eq!(auth_res.unwrap(), format!("auth-{number}"));

            // Consuming part `number` advances the lookahead window by exactly 1 part (up to 10).
            let expected_fetched = (number + 4).min(10) as usize;
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    if signed_parts.lock().unwrap().len() >= expected_fetched {
                        break;
                    }
                    completed_notify.notified().await;
                }
            })
            .await
            .expect("lookahead window should advance as parts are consumed");
            if number <= 6 {
                let mut seen = signed_parts.lock().unwrap().clone();
                seen.sort_unstable();
                assert_eq!(seen, (1..=(number + 4)).collect::<Vec<_>>());
            }
        }

        assert_eq!(
            fallback_calls.load(Ordering::SeqCst),
            0,
            "fresh prefetched entries must be served without duplicate RPCs"
        );
        {
            let counts = rpc_counts.lock().unwrap();
            assert_eq!(counts.len(), 10);
            for n in 1..=10u64 {
                assert_eq!(counts.get(&n), Some(&1), "part {n} must be signed exactly once");
            }
        }
        assert!(peak_inflight.load(Ordering::SeqCst) <= 2);
        prefetcher.shutdown().await;
    }

    #[tokio::test]
    async fn lookahead_prefetcher_rejects_stale_entries_and_resigns_transparently() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let token = CancellationToken::new();
        let fetched_timestamps = Arc::new(Mutex::new(HashMap::<u64, Instant>::new()));
        let prefetcher = PartAuthPrefetcher::spawn_with_signer(
            vec![1, 2, 3, 4, 5],
            3,
            PREFETCH_AUTH_MAX_AGE,
            &token,
            {
                let fetched_timestamps = fetched_timestamps.clone();
                move |number, _tok| {
                    let fetched_timestamps = fetched_timestamps.clone();
                    async move {
                        let fetched_at = Instant::now();
                        fetched_timestamps.lock().unwrap().insert(number, fetched_at);
                        let auth = if number == 4 || number == 5 {
                            let mut transient = err("SERVER", "transient auth 503");
                            transient.http_status = Some(503);
                            Err(transient)
                        } else {
                            Ok(format!("prefetched-{number}"))
                        };
                        PrefetchedAuth {
                            date: format!("prefetched-date-{number}"),
                            auth,
                            fetched_at,
                        }
                    }
                }
            },
        );
        let handle = prefetcher.handle();
        let fallback_calls = Arc::new(AtomicUsize::new(0));

        // Part 1 at 599s (< 600s): still fresh, served directly without fallback.
        let fc = fallback_calls.clone();
        let ts_map = fetched_timestamps.clone();
        let (d1, a1) = resolve_part_auth_with_clock(
            Some(&handle),
            1,
            &token,
            move || ts_map.lock().unwrap()[&1] + Duration::from_secs(599),
            move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async { ("resigned-date-1".into(), Ok("resigned-1".into())) }
            },
        )
        .await
        .unwrap();
        assert_eq!(d1, "prefetched-date-1");
        assert_eq!(a1.unwrap(), "prefetched-1");
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 0);

        // Part 2 at exactly 600s (>= 600s): rejected as stale and transparently re-signed.
        let fc = fallback_calls.clone();
        let ts_map = fetched_timestamps.clone();
        let (d2, a2) = resolve_part_auth_with_clock(
            Some(&handle),
            2,
            &token,
            move || ts_map.lock().unwrap()[&2] + PREFETCH_AUTH_MAX_AGE,
            move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async { ("resigned-date-2".into(), Ok("resigned-2".into())) }
            },
        )
        .await
        .unwrap();
        assert_eq!(d2, "resigned-date-2");
        assert_eq!(a2.unwrap(), "resigned-2");
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 1);

        // Part 3 at 605s (> 600s): rejected as stale and transparently re-signed.
        let fc = fallback_calls.clone();
        let ts_map = fetched_timestamps.clone();
        let (d3, a3) = resolve_part_auth_with_clock(
            Some(&handle),
            3,
            &token,
            move || ts_map.lock().unwrap()[&3] + Duration::from_secs(605),
            move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async { ("resigned-date-3".into(), Ok("resigned-3".into())) }
            },
        )
        .await
        .unwrap();
        assert_eq!(d3, "resigned-date-3");
        assert_eq!(a3.unwrap(), "resigned-3");
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);

        // Part 4: fresh transient error (< 600s) is forwarded to put_part's retry budget without fallback.
        let fc = fallback_calls.clone();
        let ts_map = fetched_timestamps.clone();
        let (d4, a4) = resolve_part_auth_with_clock(
            Some(&handle),
            4,
            &token,
            move || ts_map.lock().unwrap()[&4] + Duration::from_secs(5),
            move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async { ("resigned-date-4".into(), Ok("resigned-4".into())) }
            },
        )
        .await
        .unwrap();
        assert_eq!(d4, "prefetched-date-4");
        assert_eq!(a4.unwrap_err().http_status, Some(503));
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 2);

        // Part 5: stale transient error (>= 600s) is discarded and re-signed fresh.
        let fc = fallback_calls.clone();
        let ts_map = fetched_timestamps.clone();
        let (d5, a5) = resolve_part_auth_with_clock(
            Some(&handle),
            5,
            &token,
            move || ts_map.lock().unwrap()[&5] + PREFETCH_AUTH_MAX_AGE,
            move || {
                fc.fetch_add(1, Ordering::SeqCst);
                async { ("resigned-date-5".into(), Ok("resigned-5".into())) }
            },
        )
        .await
        .unwrap();
        assert_eq!(d5, "resigned-date-5");
        assert_eq!(a5.unwrap(), "resigned-5");
        assert_eq!(fallback_calls.load(Ordering::SeqCst), 3);

        prefetcher.shutdown().await;

        // Also verify real wall-clock expiry through resolve_part_auth().
        let wall_token = CancellationToken::new();
        let wall_prefetcher = PartAuthPrefetcher::spawn_with_signer(
            vec![1, 2],
            2,
            Duration::from_millis(15),
            &wall_token,
            |number, _tok| async move {
                PrefetchedAuth {
                    date: format!("short-date-{number}"),
                    auth: Ok(format!("short-auth-{number}")),
                    fetched_at: Instant::now(),
                }
            },
        );
        let wall_handle = wall_prefetcher.handle();
        tokio::time::sleep(Duration::from_millis(35)).await;
        let (dw, aw) = resolve_part_auth(Some(&wall_handle), 1, &wall_token, || async {
            ("fresh-date-1".into(), Ok("fresh-auth-1".into()))
        })
        .await
        .unwrap();
        assert_eq!(dw, "fresh-date-1");
        assert_eq!(aw.unwrap(), "fresh-auth-1");
        wall_prefetcher.shutdown().await;
    }

    #[tokio::test]
    async fn lookahead_prefetcher_cancellation_terminates_immediately_without_hanging_tasks() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct LiveGuard(Arc<AtomicUsize>);
        impl Drop for LiveGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }

        let token = CancellationToken::new();
        let live_rpcs = Arc::new(AtomicUsize::new(0));
        let started_notify = Arc::new(tokio::sync::Notify::new());

        let prefetcher = PartAuthPrefetcher::spawn_with_signer(
            (1..=8).collect(),
            3, // max_inflight = 3
            PREFETCH_AUTH_MAX_AGE,
            &token,
            {
                let live_rpcs = live_rpcs.clone();
                let started_notify = started_notify.clone();
                move |_number, _tok| {
                    let live_rpcs = live_rpcs.clone();
                    let started_notify = started_notify.clone();
                    async move {
                        live_rpcs.fetch_add(1, Ordering::SeqCst);
                        let _guard = LiveGuard(live_rpcs);
                        started_notify.notify_waiters();
                        // Simulate a hung upstream /file/upload/auth connection.
                        std::future::pending::<PrefetchedAuth>().await
                    }
                }
            },
        );
        let handle = prefetcher.handle();

        // Wait until all 3 concurrent RPC slots are occupied by hung tasks.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if live_rpcs.load(Ordering::SeqCst) >= 3 {
                    break;
                }
                started_notify.notified().await;
            }
        })
        .await
        .expect("3 in-flight prefetch RPCs should start");

        // Spawn a consumer blocked waiting on part 4 (not yet dispatched).
        let fallback_called = Arc::new(AtomicUsize::new(0));
        let consumer = tokio::spawn({
            let handle = handle.clone();
            let tok = token.clone();
            let fc = fallback_called.clone();
            async move {
                resolve_part_auth(Some(&handle), 4, &tok, move || {
                    fc.fetch_add(1, Ordering::SeqCst);
                    async { ("unused".into(), Ok("unused".into())) }
                })
                .await
            }
        });
        tokio::task::yield_now().await;

        // Cancel parent token: both consumer and prefetcher driver + all child RPCs must exit immediately.
        token.cancel();

        let consumer_res = tokio::time::timeout(Duration::from_secs(2), consumer)
            .await
            .expect("blocked consumer must unblock on cancellation")
            .unwrap();
        assert_eq!(consumer_res.unwrap_err().code, "ABORTED");
        assert_eq!(fallback_called.load(Ordering::SeqCst), 0);

        tokio::time::timeout(Duration::from_secs(2), prefetcher.shutdown())
            .await
            .expect("prefetcher shutdown must not hang on stuck RPCs");
        assert_eq!(
            live_rpcs.load(Ordering::SeqCst),
            0,
            "all spawned prefetch RPC tasks must be aborted and cleaned up"
        );

        // Subsequent calls after cancellation also fail fast with ABORTED.
        let after = resolve_part_auth(Some(&handle), 1, &token, || async {
            ("unused".into(), Ok("unused".into()))
        })
        .await
        .unwrap_err();
        assert_eq!(after.code, "ABORTED");
    }

    #[tokio::test]
    async fn lookahead_prefetcher_sequential_fallback_rebuilds_without_hash_context() {
        let token_parallel = CancellationToken::new();
        let prefetcher_parallel = PartAuthPrefetcher::spawn_with_signer(
            vec![1, 2, 3],
            3,
            PREFETCH_AUTH_MAX_AGE,
            &token_parallel,
            |number, _tok| async move {
                PrefetchedAuth {
                    date: format!("ctx-date-{number}"),
                    auth: Ok(format!("ctx-auth-{number}")),
                    fetched_at: Instant::now(),
                }
            },
        );
        let parallel_handle = prefetcher_parallel.handle();
        let (_, first_auth) = resolve_part_auth(Some(&parallel_handle), 1, &token_parallel, || async {
            ("fallback".into(), Ok("fallback".into()))
        })
        .await
        .unwrap();
        assert_eq!(first_auth.unwrap(), "ctx-auth-1");

        // Simulate PARALLEL_UNSUPPORTED cancelling iteration 1 and rebuilding for sequential mode.
        token_parallel.cancel();
        prefetcher_parallel.shutdown().await;

        let token_seq = CancellationToken::new();
        let prefetcher_seq = PartAuthPrefetcher::spawn_with_signer(
            vec![1, 2, 3],
            1,
            PREFETCH_AUTH_MAX_AGE,
            &token_seq,
            |number, _tok| async move {
                PrefetchedAuth {
                    date: format!("plain-date-{number}"),
                    auth: Ok(format!("plain-auth-{number}")),
                    fetched_at: Instant::now(),
                }
            },
        );
        let seq_handle = prefetcher_seq.handle();
        for number in 1..=3u64 {
            let (date, auth) = resolve_part_auth(Some(&seq_handle), number, &token_seq, || async {
                ("fallback".into(), Ok("fallback".into()))
            })
            .await
            .unwrap();
            assert_eq!(date, format!("plain-date-{number}"));
            assert_eq!(auth.unwrap(), format!("plain-auth-{number}"));
        }
        prefetcher_seq.shutdown().await;
    }

    #[tokio::test]
    async fn dual_thread_inspect_matches_reference_digests_and_exports_std_contexts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multipart_dual_thread.bin");
        // 3 parts of 64 KiB + 17 trailing bytes = 196_625 bytes
        let part_span = 65_536u64;
        let bytes: Vec<u8> = (0..(part_span as usize * 3 + 17))
            .map(|i| ((i * 37 + i / 13) % 256) as u8)
            .collect();
        std::fs::write(&path, &bytes).unwrap();
        let stamp = FileStamp::from(&std::fs::metadata(&path).unwrap()).unwrap();
        let token = CancellationToken::new();

        // Multipart inspect: verifies dual-thread MD5 + Sha1State + both legacy and std contexts.
        let insp = inspect(&path, &stamp, Some(part_span), &token)
            .await
            .unwrap();
        assert_eq!(insp.md5, format!("{:x}", Md5::digest(&bytes)));
        assert_eq!(insp.sha1, format!("{:x}", Sha1::digest(&bytes)));
        assert_eq!(insp.contexts.keys().copied().collect::<Vec<_>>(), vec![2, 3, 4]);
        assert_eq!(
            insp.std_contexts.keys().copied().collect::<Vec<_>>(),
            vec![2, 3, 4]
        );
        assert_eq!(insp.part_md5.len(), 4);
        for part_no in 1..=4u64 {
            let start = ((part_no - 1) * part_span) as usize;
            let end = (start + part_span as usize).min(bytes.len());
            assert_eq!(
                insp.part_md5[&part_no],
                format!("{:x}", Md5::digest(&bytes[start..end])),
                "part {part_no} md5 mismatch"
            );
        }

        // Cross-check exported StdSha1Ctx and base64 context against independent Sha1State.
        let mut ref_state = Sha1State::new();
        for part_no in 2..=4u64 {
            let prev_start = ((part_no - 2) * part_span) as usize;
            let prev_end = ((part_no - 1) * part_span) as usize;
            ref_state.update(&bytes[prev_start..prev_end]).unwrap();
            let expected_std = ref_state.export_std_ctx().unwrap();
            assert_eq!(insp.std_contexts[&part_no], expected_std);
            assert_eq!(expected_std.part_offset, (part_no - 1) * part_span);
            assert_eq!(insp.contexts[&part_no], ref_state.export_base64().unwrap());
        }

        // Single-part inspect: exercises ring::digest SHA-1 fast path.
        let single_insp = inspect(&path, &stamp, Some(4 * 1024 * 1024), &token)
            .await
            .unwrap();
        assert_eq!(single_insp.md5, insp.md5);
        assert_eq!(single_insp.sha1, insp.sha1);
        assert!(single_insp.contexts.is_empty());
        assert!(single_insp.std_contexts.is_empty());
        assert_eq!(single_insp.part_md5.get(&1), Some(&single_insp.md5));
    }

    #[test]
    fn std_wire_protocol_builders_match_verified_contract() {
        let single = build_std_single_pre_body(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "pdir-1",
            123_456,
            "photo.jpg",
            "image/jpeg",
            1_700_000_000_000,
            1_700_000_123_456,
        );
        assert_eq!(single["pds_version"], "std");
        assert_eq!(single["header_ver"], "std");
        assert_eq!(single["upload_type"], "single_part");
        assert_eq!(single["sha1"], "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(single["md5"], "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb");
        assert_eq!(single["pdir_fid"], "pdir-1");
        assert_eq!(single["dir_name"], "");
        assert_eq!(single["size"], 123_456);
        assert_eq!(single["file_name"], "photo.jpg");
        assert_eq!(single["format_type"], "image/jpeg");
        assert_eq!(single["parallel_upload"], true);
        assert_eq!(single["l_created_at"], 1_700_000_000_000_u64);
        assert_eq!(single["l_updated_at"], 1_700_000_123_456_u64);
        assert_eq!(
            single["part_info_list"],
            json!([{
                "content_type": "application/json",
                "part_number": 1,
                "part_size": 123_456
            }])
        );

        // Batch-50 chunking + parallel_sha1_ctx only on part_number > 1 when with_context=true.
        let mut std_ctxs = BTreeMap::new();
        for pno in 2..=60u64 {
            std_ctxs.insert(
                pno,
                StdSha1Ctx {
                    h: [1, 2, 3, 4, pno as u32],
                    part_offset: (pno - 1) * 4 * 1024 * 1024,
                },
            );
        }
        let parts_60: Vec<(u64, u64)> = (1..=60u64).map(|n| (n, 4 * 1024 * 1024)).collect();
        let req_ctx = build_std_get_upload_urls_body("task-9", "up-9", &parts_60, &std_ctxs, true);
        assert_eq!(req_ctx["header_ver"], "std");
        assert_eq!(req_ctx["task_id"], "task-9");
        assert_eq!(req_ctx["upload_id"], "up-9");
        let list = req_ctx["part_info_list"].as_array().unwrap();
        assert_eq!(list.len(), STD_GET_UPLOAD_URLS_BATCH);
        assert_eq!(list[0]["part_number"], 1);
        assert_eq!(list[0]["content_type"], "application/json");
        assert!(list[0].get("parallel_sha1_ctx").is_none());
        assert_eq!(list[1]["part_number"], 2);
        assert_eq!(
            list[1]["parallel_sha1_ctx"],
            json!({ "h": [1, 2, 3, 4, 2], "part_offset": 4 * 1024 * 1024 })
        );
        assert_eq!(list[49]["part_number"], 50);
        assert_eq!(
            list[49]["parallel_sha1_ctx"]["part_offset"],
            49 * 4 * 1024 * 1024
        );

        // Sequential fallback (with_context=false) must omit parallel_sha1_ctx on all parts.
        let req_seq = build_std_get_upload_urls_body("task-9", "up-9", &parts_60[..3], &std_ctxs, false);
        for item in req_seq["part_info_list"].as_array().unwrap() {
            assert!(item.get("parallel_sha1_ctx").is_none());
        }

        // Finish body orders parts by ascending part_number, quotes ETags once, and sets pds_version="std".
        let mut done = BTreeMap::new();
        done.insert(2, "\"etag-2\"".to_string());
        done.insert(1, "etag-1".to_string());
        let fin = build_std_finish_body("task-9", &done);
        assert_eq!(
            fin,
            json!({
                "task_id": "task-9",
                "pds_version": "std",
                "part_info_list": [
                    { "etag": "\"etag-1\"", "part_number": 1 },
                    { "etag": "\"etag-2\"", "part_number": 2 }
                ]
            })
        );
    }

    #[test]
    fn parse_std_single_signed_part_prefers_official_part_info_list_with_mock_fallback() {
        let official = json!({
            "task_id": "t-real",
            "headers": { "x-oss-date": "Tue, 15 Oct 2026 00:00:00 GMT" },
            "part_info_list": [{
                "part_number": 1,
                "upload_url": "https://ul-sz.pds.quark.cn/real-part-1",
                "signature_info": { "signature": "OSS real-sig" },
                "headers": { "x-oss-user-agent": OSS_USER_AGENT }
            }]
        });
        let parsed = parse_std_single_signed_part(&official).expect("must parse part_info_list[0]");
        assert_eq!(parsed.raw_url, "https://ul-sz.pds.quark.cn/real-part-1");
        assert_eq!(parsed.signature, "OSS real-sig");
        assert!(parsed.headers.iter().any(|(k, _)| k == "x-oss-date"));
        assert!(parsed.headers.iter().any(|(k, _)| k == "x-oss-user-agent"));

        let legacy_mock = json!({
            "task_id": "t-mock",
            "upload_urls": [{
                "part_number": 1,
                "upload_url": "https://ul-sz.pds.quark.cn/mock-part-1",
                "signature_info": { "signature": "OSS mock-sig" }
            }]
        });
        let parsed_mock =
            parse_std_single_signed_part(&legacy_mock).expect("must preserve upload_urls fallback");
        assert_eq!(parsed_mock.raw_url, "https://ul-sz.pds.quark.cn/mock-part-1");
        assert_eq!(parsed_mock.signature, "OSS mock-sig");
    }

    #[test]
    fn upload_session_reset_biz_codes_and_checkpoint_reset_behavior() {
        for code in [43001, 43005, 43006, 43008] {
            assert!(is_upload_session_reset_biz(Some(code)), "biz {code} must reset session");
        }
        for other in [None, Some(0), Some(31001), Some(41060), Some(43002)] {
            assert!(!is_upload_session_reset_biz(other));
        }

        // Old checkpoints without std_disabled deserialize cleanly with std_disabled=false.
        let legacy_cp: Checkpoint = serde_json::from_value(json!({
            "size": 1024,
            "std_mode": true,
            "phase": "completed"
        }))
        .unwrap();
        assert!(!legacy_cp.std_disabled);

        let mut cp = Checkpoint {
            size: 2048,
            md5: "0123456789abcdef0123456789abcdef".into(),
            sha1: "0123456789abcdef0123456789abcdef01234567".into(),
            baseline: Some(Vec::new()),
            pre: Some(json!({"task_id": "dead-task"})),
            part_size: 4 * 1024 * 1024,
            legacy_part_size: 4 * 1024 * 1024,
            phase: "finish_started".into(),
            returned_fid: Some("fid-dead".into()),
            std_mode: true,
            ..Default::default()
        };
        cp.parts.insert(1, "0123456789abcdef0123456789abcdef".into());
        reset_dead_upload_session(&mut cp);
        cp.std_disabled = true;
        assert!(cp.pre.is_none());
        assert!(cp.parts.is_empty());
        assert!(cp.phase.is_empty());
        assert!(cp.returned_fid.is_none());
        assert!(!cp.std_mode);
        assert!(cp.std_disabled);
        assert!(checkpoint_invariants_valid(&cp));
        assert!(should_write_checkpoint_sidecar(&cp));
        // Content digests and baseline stay preserved for immediate legacy retry.
        assert_eq!(cp.md5, "0123456789abcdef0123456789abcdef");
        assert!(cp.baseline.is_some());
    }

    #[test]
    fn legacy_pre_body_includes_empty_file_hashes_and_actual_file_timestamps() {
        let empty = build_legacy_pre_body(
            "pdir-0",
            0,
            "empty.txt",
            "text/plain",
            true,
            1_700_000_000_000,
            1_700_000_005_000,
        );
        assert_eq!(empty["sha1"], EMPTY_FILE_SHA1);
        assert_eq!(empty["md5"], EMPTY_FILE_MD5);
        assert_eq!(empty["l_created_at"], 1_700_000_000_000_u64);
        assert_eq!(empty["l_updated_at"], 1_700_000_005_000_u64);

        let non_empty = build_legacy_pre_body(
            "pdir-0",
            128,
            "data.bin",
            "application/octet-stream",
            false,
            1_700_000_000_000,
            1_700_000_005_000,
        );
        assert!(non_empty.get("sha1").is_none());
        assert!(non_empty.get("md5").is_none());
        assert_eq!(non_empty["parallel_upload"], false);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("ts.txt");
        std::fs::write(&path, b"abc").unwrap();
        let mtime = UNIX_EPOCH + Duration::from_secs(1_712_345_678);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_times(std::fs::FileTimes::new().set_modified(mtime))
            .unwrap();
        let stamp = FileStamp::from(&std::fs::metadata(&path).unwrap()).unwrap();
        assert_eq!(stamp.updated_at_ms(), 1_712_345_678_000);
        assert!(stamp.created_at_ms() > 0);
    }

    #[tokio::test]
    async fn put_404_no_such_upload_maps_to_no_such_upload_on_both_std_and_legacy() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let payload = bytes::Bytes::from_static(b"part-data");
        let md5 = format!("{:x}", Md5::digest(&payload));

        let (url, handle) = fixture(
            "404 Not Found",
            "<?xml version=\"1.0\"?><Error><Code>NoSuchUpload</Code></Error>",
            None,
        );
        let std_err = put_std_part(
            &client,
            url,
            &[],
            "OSS sig",
            payload.clone(),
            &md5,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
        handle.join().unwrap();
        assert_eq!(std_err.code, "NO_SUCH_UPLOAD");
        assert_eq!(std_err.http_status, Some(404));

        let (url, handle) = fixture(
            "404 Not Found",
            "<?xml version=\"1.0\"?><Error><Code>NoSuchUpload</Code></Error>",
            None,
        );
        let legacy_err = put_request(
            &client,
            url,
            "application/octet-stream",
            "date",
            "fixture-auth",
            payload,
            None,
        )
        .await
        .unwrap_err();
        handle.join().unwrap();
        assert_eq!(legacy_err.code, "NO_SUCH_UPLOAD");
        assert_eq!(legacy_err.http_status, Some(404));
    }

    #[tokio::test]
    async fn dead_upload_session_handler_triggers_std_fallback_and_respects_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let (manager, task_id) = crate::manager::fixture(dir.path());
        let gen = manager.bound_generation().unwrap();
        let tel = Arc::new(RunTelemetry::new(1, 1, false));

        // 1. Cancelled token must NOT wipe checkpoint.
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let mut cp_cancel = Checkpoint {
            size: 11,
            md5: "0123456789abcdef0123456789abcdef".into(),
            sha1: "0123456789abcdef0123456789abcdef01234567".into(),
            baseline: Some(Vec::new()),
            pre: Some(json!({"task_id": "keep-me"})),
            phase: "finish_started".into(),
            std_mode: true,
            ..Default::default()
        };
        let mut err_43001 = err("SERVER", "43001");
        err_43001.biz_code = Some(43001);
        let cancel_res = handle_dead_upload_session(
            &manager,
            &task_id,
            "0",
            "archive.zip",
            &mut cp_cancel,
            true,
            err_43001.clone(),
            &cancelled,
            gen,
            &tel,
        )
        .await
        .unwrap_err();
        assert_eq!(cancel_res.code, "ABORTED");
        assert!(cp_cancel.pre.is_some());

        // 2. std_mode + biz 43001 resets dead session, sets std_disabled=true, returns STD_FALLBACK_RETRY_CODE.
        let mut cp_std = cp_cancel.clone();
        cp_std.parts.insert(1, "0123456789abcdef0123456789abcdef".into());
        let fallback_err = finalize_dead_upload_session(
            &manager,
            &task_id,
            &mut cp_std,
            true,
            err_43001,
            &tel,
        )
        .unwrap_err();
        assert_eq!(fallback_err.code, STD_FALLBACK_RETRY_CODE);
        assert!(cp_std.pre.is_none());
        assert!(cp_std.parts.is_empty());
        assert!(cp_std.phase.is_empty());
        assert!(!cp_std.std_mode);
        assert!(cp_std.std_disabled);
        let persisted: Checkpoint =
            serde_json::from_value(manager.task(&task_id).unwrap().checkpoint).unwrap();
        assert!(persisted.std_disabled);
        assert!(persisted.pre.is_none());

        // 3. biz 43005 resets dead session without forcing std_disabled and returns original error.
        let mut cp_43005 = cp_cancel;
        let mut err_43005 = err("SERVER", "43005");
        err_43005.biz_code = Some(43005);
        let res_43005 = finalize_dead_upload_session(
            &manager,
            &task_id,
            &mut cp_43005,
            true,
            err_43005,
            &tel,
        )
        .unwrap_err();
        assert_eq!(res_43005.biz_code, Some(43005));
        assert!(cp_43005.pre.is_none());
        assert!(!cp_43005.std_disabled);
    }

    #[tokio::test]
    async fn put_std_part_verifies_etag_forwards_common_headers_omits_cookies_and_rate_limits() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let payload = bytes::Bytes::from_static(b"std-protocol-part-payload");
        let md5 = format!("{:x}", Md5::digest(&payload));

        // Common headers filter out forbidden overrides (host/content-length/authorization/content-type/cookie)
        // while preserving OSS signing headers (e.g. x-oss-date, x-oss-user-agent).
        let common = vec![
            ("Host".to_string(), "evil.example.com".to_string()),
            ("Content-Length".to_string(), "999999".to_string()),
            ("Authorization".to_string(), "wrong-auth".to_string()),
            ("Content-Type".to_string(), "text/plain".to_string()),
            ("Cookie".to_string(), "session=secret".to_string()),
            ("x-oss-date".to_string(), "Tue, 15 Oct 2026 00:00:00 GMT".to_string()),
            ("x-oss-user-agent".to_string(), OSS_USER_AGENT.to_string()),
        ];
        let (url, handle) = fixture("200 OK", "", Some(&md5.to_ascii_uppercase()));
        let etag = put_std_part(
            &client,
            url,
            &common,
            "OSS std-sig-123",
            payload.clone(),
            &md5,
            None,
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(etag, md5.to_ascii_uppercase());
        let raw_req = String::from_utf8(handle.join().unwrap())
            .unwrap()
            .to_ascii_lowercase();
        assert!(raw_req.contains("authorization: oss std-sig-123\r\n"));
        assert!(raw_req.contains("content-type: application/json\r\n"));
        assert!(raw_req.contains("x-oss-date: tue, 15 oct 2026 00:00:00 gmt\r\n"));
        assert!(!raw_req.contains("cookie:"));
        assert!(!raw_req.contains("evil.example.com"));
        assert!(raw_req.ends_with("std-protocol-part-payload"));

        // Mismatched ETag fails closed with CONTENT_MISMATCH.
        let (url, handle) = fixture("200 OK", "", Some("00000000000000000000000000000000"));
        assert_eq!(
            put_std_part(
                &client,
                url,
                &[],
                "OSS std-sig-123",
                payload.clone(),
                &md5,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "CONTENT_MISMATCH"
        );
        handle.join().unwrap();

        // 403 maps to SIGNATURE_EXPIRED for clean getUploadUrls re-signing.
        let (url, handle) = fixture("403 Forbidden", "", None);
        assert_eq!(
            put_std_part(
                &client,
                url,
                &[],
                "OSS expired",
                payload.clone(),
                &md5,
                None,
                None,
                None,
                None,
            )
            .await
            .unwrap_err()
            .code,
            "SIGNATURE_EXPIRED"
        );
        handle.join().unwrap();

        // Rate limiter applies to std PUT body streaming.
        let big = bytes::Bytes::from(vec![7u8; 128 * 1024]);
        let big_md5 = format!("{:x}", Md5::digest(&big));
        let (url, handle) = fixture("200 OK", "", Some(&big_md5));
        let started = Instant::now();
        let tag = put_std_part(
            &client,
            url,
            &[],
            "OSS std-sig-rate",
            big.clone(),
            &big_md5,
            Some(Arc::new(UploadRate::new(512 * 1024))),
            None,
            None,
            None,
        )
        .await
        .unwrap();
        assert_eq!(tag, big_md5);
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "std PUT must honor UploadRate limiter"
        );
        assert!(handle.join().unwrap().ends_with(&big));
    }

    #[test]
    fn choose_std_part_size_upgrades_large_4mib_uploads_safely() {
        let mib = 1024 * 1024;
        assert_eq!(choose_std_part_size(10 * mib, 4 * mib), 4 * mib);
        assert_eq!(choose_std_part_size(32 * mib, 4 * mib), 8 * mib);
        assert_eq!(choose_std_part_size(255 * mib, 4 * mib), 8 * mib);
        assert_eq!(choose_std_part_size(256 * mib, 4 * mib), 16 * mib);
        assert_eq!(choose_std_part_size(2048 * mib, 4 * mib), 16 * mib);
        // Non-4MiB server sizes are preserved untouched.
        assert_eq!(choose_std_part_size(3072 * mib, 20 * mib), 20 * mib);
    }

    #[test]
    fn resolve_upload_cloud_name_prefers_non_empty_cloud_name_over_local_filename() {
        let local = Path::new("/tmp/raw:bad*name.txt");
        assert_eq!(
            resolve_upload_cloud_name(Some("raw_bad_name (1).txt"), local).unwrap(),
            "raw_bad_name (1).txt"
        );
        // Empty or missing cloud_name falls back to the local basename.
        assert_eq!(
            resolve_upload_cloud_name(Some(""), local).unwrap(),
            "raw:bad*name.txt"
        );
        assert_eq!(
            resolve_upload_cloud_name(None, local).unwrap(),
            "raw:bad*name.txt"
        );
        // Missing both cloud_name and local basename fails with UPLOAD_SOURCE_NAME.
        let root_only = Path::new("/");
        assert_eq!(
            resolve_upload_cloud_name(None, root_only).unwrap_err().code,
            "UPLOAD_SOURCE_NAME"
        );
    }

    #[tokio::test]
    async fn dead_session_reset_matching_covers_biz_codes_404_not_found_and_std_fallback() {
        for biz in [43001_i64, 43005, 43006, 43008] {
            let mut e = err("SERVER", format!("biz {biz}"));
            e.biz_code = Some(biz);
            assert!(is_upload_session_reset_error(&e), "expected biz {biz} to reset");
            assert!(is_complete_session_reset_error(&e));
        }

        let mut http_404 = err("SERVER", "missing upload");
        http_404.http_status = Some(404);
        assert!(is_upload_session_reset_error(&http_404));
        assert!(is_complete_session_reset_error(&http_404));

        let no_such = err("NO_SUCH_UPLOAD", "NoSuchUpload");
        assert!(is_upload_session_reset_error(&no_such));
        assert!(is_complete_session_reset_error(&no_such));

        // NOT_FOUND resets complete/finish retry paths without resetting unrelated calls.
        let not_found = err("NOT_FOUND", "not found");
        assert!(!is_upload_session_reset_error(&not_found));
        assert!(is_complete_session_reset_error(&not_found));

        // Transient / auth / non-404 errors must NOT wipe the upload session.
        let mut http_500 = err("SERVER", "internal");
        http_500.http_status = Some(500);
        let sig_exp = err("SIGNATURE_EXPIRED", "expired");
        let rate = err("RATE_LIMIT", "429");
        for keep in [http_500, sig_exp, rate] {
            assert!(!is_upload_session_reset_error(&keep));
            assert!(!is_complete_session_reset_error(&keep));
        }

        // Verify std_mode fallback triggers for 43006 / 43008 when allow_std_legacy_fallback = true,
        // and resets without disabling std when allow_std_legacy_fallback = false.
        let dir = tempfile::tempdir().unwrap();
        let (manager, task_id) = crate::manager::fixture(dir.path());
        let tel = Arc::new(RunTelemetry::new(1, 1, false));
        for biz in [43006_i64, 43008] {
            let mut cp = Checkpoint {
                size: 16,
                md5: "0123456789abcdef0123456789abcdef".into(),
                sha1: "0123456789abcdef0123456789abcdef01234567".into(),
                pre: Some(json!({ "task_id": "dead-task" })),
                phase: "parts".into(),
                std_mode: true,
                ..Default::default()
            };
            let mut e = err("SERVER", format!("biz {biz}"));
            e.biz_code = Some(biz);
            let out = finalize_dead_upload_session(&manager, &task_id, &mut cp, true, e, &tel)
                .unwrap_err();
            assert_eq!(out.code, STD_FALLBACK_RETRY_CODE);
            assert!(cp.pre.is_none());
            assert!(cp.phase.is_empty());
            assert!(cp.std_disabled);
        }

        // Legacy complete_oss 404 resets phase & pre instead of stranding in complete_started.
        let mut cp_legacy = Checkpoint {
            size: 16,
            md5: "0123456789abcdef0123456789abcdef".into(),
            sha1: "0123456789abcdef0123456789abcdef01234567".into(),
            pre: Some(json!({ "task_id": "legacy-dead" })),
            phase: "complete_started".into(),
            std_mode: false,
            ..Default::default()
        };
        let mut err_404 = err("SERVER", "HTTP 404");
        err_404.http_status = Some(404);
        let out =
            finalize_dead_upload_session(&manager, &task_id, &mut cp_legacy, false, err_404, &tel)
                .unwrap_err();
        assert_eq!(out.http_status, Some(404));
        assert!(cp_legacy.pre.is_none());
        assert!(cp_legacy.phase.is_empty());
        assert!(!cp_legacy.std_disabled);
    }

    #[test]
    fn t1_definitive_rejection_accepts_http_200_business_errors_and_rejects_ambiguous_failures() {
        // HTTP 200 carrying Quark's JSON capacity rejection (code 32003 -> NO_SPACE) must be definitive.
        let mut http_200_no_space = err("NO_SPACE", "网盘容量不足");
        http_200_no_space.http_status = Some(200);
        http_200_no_space.biz_code = Some(32003);
        assert!(is_definitive_rejection(&http_200_no_space));
        assert!(!is_std_fallback_rejection(&http_200_no_space));

        // HTTP 400 carrying the same capacity rejection must also be definitive.
        let mut http_400_no_space = err("NO_SPACE", "网盘容量不足");
        http_400_no_space.http_status = Some(400);
        http_400_no_space.biz_code = Some(32003);
        assert!(is_definitive_rejection(&http_400_no_space));

        // Other definitive business rejections wrapped in HTTP 200 must return true.
        for code in ["INVALID_ARG", "FORBIDDEN", "NAME_CONFLICT", "CONFLICT", "QUOTA_EXCEEDED"] {
            let mut e = err(code, "business rejection");
            e.http_status = Some(200);
            assert!(is_definitive_rejection(&e), "HTTP 200 + {code} should be definitive");
        }

        // Network/timeout/5xx/SERVER/COMMIT_UNCERTAIN/UNKNOWN must NOT be treated as definitive rejections.
        for (status, code) in [
            (None, "NETWORK"),
            (None, "TIMEOUT"),
            (None, "SERVER"),
            (None, "COMMIT_UNCERTAIN"),
            (Some(200), "SERVER"),
            (Some(200), "UNKNOWN"),
            (Some(200), "COMMIT_UNCERTAIN"),
            (Some(408), "TIMEOUT"),
            (Some(429), "RATE_LIMIT"),
            (Some(500), "NO_SPACE"),
            (Some(502), "SERVER"),
            (Some(503), "SERVER"),
            (Some(504), "TIMEOUT"),
        ] {
            let mut e = err(code, "uncertain");
            e.http_status = status;
            assert!(
                !is_definitive_rejection(&e),
                "status={status:?} code={code} must not be definitive"
            );
        }
    }

    #[tokio::test]
    async fn t2_dead_upload_session_three_state_classification_and_checkpoint_preservation() {
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        let sha1 = "a9993e364706816aba3e25717850c26c9cd0d89d";
        let base_cp = || {
            let mut cp = Checkpoint {
                size: 3,
                md5: md5.into(),
                sha1: sha1.into(),
                baseline: Some(Vec::new()),
                pre: Some(json!({ "task_id": "first" })),
                phase: "finish_started".into(),
                std_mode: true,
                part_size: OBSERVED_PART_BYTES,
                ..Default::default()
            };
            cp.parts.insert(1, md5.into());
            cp
        };

        // 1. Verified present in folder -> Present(fid)
        let cp = base_cp();
        let present_files = vec![json!({
            "fid": "fid-ok",
            "pdirFid": "0",
            "name": "chosen.bin",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
            "md5": md5,
        })];
        match classify_dead_session_folder_items(&present_files, "0", &cp, None, false) {
            DeadSessionConfirmOutcome::Present(fid) => assert_eq!(fid, "fid-ok"),
            other => panic!("expected Present, got {other:?}"),
        }

        // 2. Cleanly empty folder with no errors -> Absent
        assert!(matches!(
            classify_dead_session_folder_items(&[], "0", &cp, None, false),
            DeadSessionConfirmOutcome::Absent
        ));

        // 3. Multiple matching candidates -> Uncertain(CONFLICT)
        let dup_files = vec![
            json!({"fid": "f1", "pdirFid": "0", "dir": false, "size": 3, "sizeKnown": true, "md5": md5}),
            json!({"fid": "f2", "pdirFid": "0", "dir": false, "size": 3, "sizeKnown": true, "md5": md5}),
        ];
        match classify_dead_session_folder_items(&dup_files, "0", &cp, None, false) {
            DeadSessionConfirmOutcome::Uncertain(e) => assert_eq!(e.code, "CONFLICT"),
            other => panic!("expected Uncertain(CONFLICT), got {other:?}"),
        }

        // 4. New same-name candidate with unknown size -> Uncertain(COMMIT_UNCERTAIN)
        let unknown_size_files = vec![json!({
            "fid": "f-new",
            "pdirFid": "0",
            "dir": false,
            "size": 0,
            "sizeKnown": false,
        })];
        match classify_dead_session_folder_items(&unknown_size_files, "0", &cp, None, false) {
            DeadSessionConfirmOutcome::Uncertain(e) => assert_eq!(e.code, "COMMIT_UNCERTAIN"),
            other => panic!("expected Uncertain(COMMIT_UNCERTAIN), got {other:?}"),
        }

        // 5. Apply Uncertain (e.g., folder 22001 / timeout / conflict) -> checkpoint preserved untouched!
        let dir = tempfile::tempdir().unwrap();
        let (manager, task_id) = crate::manager::fixture(dir.path());
        let tel = Arc::new(RunTelemetry::new(1, 1, false));
        let token = CancellationToken::new();

        let mut err_43001 = err("SERVER", "43001");
        err_43001.biz_code = Some(43001);

        let mut err_22001 = err("FORBIDDEN", "folder inaccessible");
        err_22001.biz_code = Some(22001);
        for uncertain in [
            err_22001,
            err("TIMEOUT", "confirm timeout"),
            err("CONFLICT", "ambiguous conflict"),
        ] {
            let expected_code = uncertain.code.clone();
            let mut cp_keep = base_cp();
            store_timed(&manager, &task_id, &cp_keep, None).unwrap();
            let res = apply_dead_upload_session_outcome(
                &manager,
                &task_id,
                &mut cp_keep,
                true,
                err_43001.clone(),
                DeadSessionConfirmOutcome::Uncertain(uncertain),
                &token,
                &tel,
            )
            .unwrap_err();
            assert_eq!(res.code, expected_code);
            assert!(cp_keep.pre.is_some());
            assert_eq!(cp_keep.parts.len(), 1);
            assert_eq!(cp_keep.md5, md5);
            assert_eq!(cp_keep.sha1, sha1);
            assert_eq!(cp_keep.phase, "finish_started");
            assert!(!cp_keep.std_disabled);
        }

        // 6. Apply Present -> marks fid & phase="result"
        let mut cp_present = base_cp();
        apply_dead_upload_session_outcome(
            &manager,
            &task_id,
            &mut cp_present,
            true,
            err_43001.clone(),
            DeadSessionConfirmOutcome::Present("fid-ok".into()),
            &token,
            &tel,
        )
        .unwrap();
        assert_eq!(cp_present.phase, "result");
        assert_eq!(manager.task(&task_id).unwrap().fid.as_deref(), Some("fid-ok"));

        // 7. Apply Absent -> resets dead session and triggers legacy fallback (AUD-10)
        let mut cp_absent = base_cp();
        let res_absent = apply_dead_upload_session_outcome(
            &manager,
            &task_id,
            &mut cp_absent,
            true,
            err_43001,
            DeadSessionConfirmOutcome::Absent,
            &token,
            &tel,
        )
        .unwrap_err();
        assert_eq!(res_absent.code, STD_FALLBACK_RETRY_CODE);
        assert!(cp_absent.pre.is_none());
        assert!(cp_absent.parts.is_empty());
        assert!(cp_absent.phase.is_empty());
        assert!(cp_absent.std_disabled);
    }

    #[test]
    fn t3_upload_candidate_validation_rejects_wrong_fid_unknown_size_dir_and_wrong_parent() {
        let md5 = "900150983cd24fb0d6963f7d28e17f72";
        let cp = Checkpoint {
            size: 3,
            md5: md5.into(),
            returned_fid: Some("expected".into()),
            ..Default::default()
        };

        // Valid rapid-upload match passes both candidate and digest validation.
        let valid = json!({
            "fid": "expected",
            "pdirFid": "0",
            "name": "chosen.bin",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
            "md5": md5,
        });
        assert!(matches_upload_candidate(&valid, Some("0"), &cp));
        assert!(verified_result(&valid, &cp, true).unwrap());

        // Missing pdirFid (omitted / empty in raw /info) is still allowed when other fields match.
        let no_parent = json!({
            "fid": "expected",
            "pdirFid": "",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
            "md5": md5,
        });
        assert!(matches_upload_candidate(&no_parent, Some("0"), &cp));

        // Wrong fid must be rejected even if size, parent, and md5 match.
        let wrong_fid = json!({
            "fid": "other",
            "pdirFid": "0",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
            "md5": md5,
        });
        assert!(!matches_upload_candidate(&wrong_fid, Some("0"), &cp));

        // Directory item must be rejected.
        let dir_item = json!({
            "fid": "expected",
            "pdirFid": "0",
            "dir": true,
            "size": 3,
            "sizeKnown": true,
        });
        assert!(!matches_upload_candidate(&dir_item, Some("0"), &cp));

        // Wrong pdirFid / pdir_fid must be rejected.
        let wrong_parent = json!({
            "fid": "expected",
            "pdirFid": "other-parent",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
            "md5": md5,
        });
        assert!(!matches_upload_candidate(&wrong_parent, Some("0"), &cp));
        let wrong_parent_snake = json!({
            "fid": "expected",
            "pdir_fid": "other-parent",
            "dir": false,
            "size": 3,
            "sizeKnown": true,
        });
        assert!(!matches_upload_candidate(&wrong_parent_snake, Some("0"), &cp));

        // Zero-byte upload MUST reject sizeKnown: false and omitted sizeKnown with normalized size 0.
        let zero_cp = Checkpoint {
            size: 0,
            returned_fid: Some("expected".into()),
            ..Default::default()
        };
        let unknown_zero = json!({
            "fid": "expected",
            "pdirFid": "0",
            "dir": false,
            "size": 0,
            "sizeKnown": false,
        });
        assert!(!matches_upload_candidate(&unknown_zero, Some("0"), &zero_cp));
        let omitted_known_zero = json!({
            "fid": "expected",
            "pdirFid": "0",
            "dir": false,
            "size": 0,
        });
        assert!(!matches_upload_candidate(&omitted_known_zero, Some("0"), &zero_cp));
        let confirmed_zero = json!({
            "fid": "expected",
            "pdirFid": "0",
            "dir": false,
            "size": 0,
            "sizeKnown": true,
        });
        assert!(matches_upload_candidate(&confirmed_zero, Some("0"), &zero_cp));
    }

    #[test]
    fn t5_std_signed_part_parsers_fall_back_past_empty_or_incomplete_candidates() {
        let valid_a = json!({
            "part_number": 1,
            "upload_url": "https://ul-sz.pds.quark.cn/a-part-1",
            "signature_info": { "signature": "OSS sig-a" }
        });
        let valid_b = json!({
            "part_number": 1,
            "upload_url": "https://ul-sz.pds.quark.cn/b-part-1",
            "signature_info": { "signature": "OSS sig-b" }
        });

        // Single: incomplete part_info_list falls back to upload_urls.
        let single_fallback = parse_std_single_signed_part(&json!({
            "part_info_list": [{ "part_number": 1 }],
            "upload_urls": [valid_b]
        }))
        .expect("single parser must fall back to upload_urls");
        assert_eq!(single_fallback.raw_url, "https://ul-sz.pds.quark.cn/b-part-1");

        // Single: both valid preserves part_info_list priority.
        let single_priority = parse_std_single_signed_part(&json!({
            "part_info_list": [valid_a],
            "upload_urls": [valid_b]
        }))
        .expect("single parser must preserve priority");
        assert_eq!(single_priority.raw_url, "https://ul-sz.pds.quark.cn/a-part-1");

        // Single: both incomplete returns None.
        assert!(parse_std_single_signed_part(&json!({
            "part_info_list": [{ "part_number": 1 }],
            "upload_urls": []
        }))
        .is_none());

        // Batch: empty or incomplete upload_urls falls back to part_info_list.
        let batch_empty_fallback = parse_std_batch_signed_parts(
            &json!({
                "upload_urls": [],
                "part_info_list": [valid_b]
            }),
            &[(1, 3)],
        )
        .expect("batch parser must fall back past empty upload_urls");
        assert_eq!(
            batch_empty_fallback.get(&1).unwrap().raw_url,
            "https://ul-sz.pds.quark.cn/b-part-1"
        );

        let batch_incomplete_fallback = parse_std_batch_signed_parts(
            &json!({
                "upload_urls": [{ "part_number": 1 }],
                "part_info_list": [valid_b]
            }),
            &[(1, 3)],
        )
        .expect("batch parser must fall back past incomplete upload_urls");
        assert_eq!(
            batch_incomplete_fallback.get(&1).unwrap().raw_url,
            "https://ul-sz.pds.quark.cn/b-part-1"
        );

        // Batch: both valid preserves upload_urls priority.
        let batch_priority = parse_std_batch_signed_parts(
            &json!({
                "upload_urls": [valid_a],
                "part_info_list": [valid_b]
            }),
            &[(1, 3)],
        )
        .expect("batch parser must preserve upload_urls priority");
        assert_eq!(
            batch_priority.get(&1).unwrap().raw_url,
            "https://ul-sz.pds.quark.cn/a-part-1"
        );

        // Batch: all candidates failing returns SERVER error.
        let batch_err = parse_std_batch_signed_parts(
            &json!({
                "upload_urls": [],
                "part_info_list": [{ "part_number": 1 }]
            }),
            &[(1, 3)],
        )
        .unwrap_err();
        assert_eq!(batch_err.code, "SERVER");
    }
}
