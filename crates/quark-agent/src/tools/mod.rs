//! Agent 工具层宿主依赖与共通机制。
//!
//! 本模块定义工具层对业务能力的抽象（`HostDeps` trait），由 src-tauri 接线时用
//! `quark_core::Core` + `quark_transfer::TransferManager` 实现。这样工具层的范围校验、
//! 序列化、重试与审计可以脱离 Tauri 独立单测（qck 同构设计）。
//!
//! 语义约束（规格 §4.0，全部为 qck 实测沉淀）：
//! - `safe_info` 对 fid="0" 不发请求（真实服务端无 fid=0 对象，14001）；
//! - transient 错误重试（INVALID_ARG/NOT_FOUND/SERVER 或 bizCode 14001/21001）；
//! - recentObjects 只由本进程成功写入填充，仅在 info 失败时按 TTL 兜底；
//! - 未知数值状态不解释为成功。

mod handlers;
mod plan_delete;
#[cfg(test)]
mod tests;

pub use plan_delete::{read_text_at, read_text_at_offset};
use plan_delete::is_cached_download_fresh_async;
#[cfg(test)]
use plan_delete::is_not_found;


use crate::config::ScopeSnapshot;
use crate::policy::{
    matches_remote_scope, AgentError, AgentToolError, LocalRoot, ROOT_FID,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const MAX_PAGE_SIZE: i64 = 200;
pub const MAX_TREE_DEPTH: i64 = 8;
pub const MAX_TREE_ENTRIES: usize = 2000;
pub const MAX_TEXT_BYTES: usize = 256 * 1024;
pub const DEFAULT_TEXT_BYTES: usize = 256 * 1024;
pub const MAX_SCOPE_WALK: usize = 64;
pub const DEFAULT_WAIT_MS: u64 = 120_000;
pub const MAX_WAIT_MS: u64 = 600_000;
pub const RECENT_TTL_MS: i64 = 3 * 60 * 1000;
pub const RECENT_MAX: usize = 500;

// ---------------------------------------------------------------------------
// 宿主依赖抽象
// ---------------------------------------------------------------------------

/// boxed future 别名（宿主业务调用异步化）。
pub type DepsFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// 工具层对业务能力的最小依赖（由 host 实现）。
pub trait HostDeps: Send + Sync {
    /// 调用 quark-core 的分发（fs.* / auth.* / settings.*）。
    fn core_call<'a>(
        &'a self,
        generation: u64,
        method: &'a str,
        params: &'a Value,
    ) -> DepsFuture<'a, Result<Value, crate::policy::AgentToolError>>;
    /// 调用 quark-transfer 的分发（transfer.*）。
    fn transfer_call<'a>(
        &'a self,
        method: &'a str,
        params: &'a Value,
    ) -> DepsFuture<'a, Result<Value, crate::policy::AgentToolError>>;
    /// 当前下载目录设置（可为空字符串）。
    fn download_dir(&self) -> String;
    /// 当前登录 generation（用于会话绑定调用）。
    fn session_generation(&self) -> u64;
}

/// 近期对象兜底表：只由本进程成功写入授权范围的操作填充。
#[derive(Debug, Clone)]
struct RecentObject {
    parent_fid: String,
    name: String,
    dir: bool,
    at: i64,
    seq: u64,
}

#[derive(Debug, Clone)]
struct StagedEntry {
    task_ids: Vec<String>,
    dir: PathBuf,
}

/// 工具层共享状态（进程内）。
pub struct ToolShared {
    recent: Mutex<HashMap<String, RecentObject>>,
    recent_seq: std::sync::atomic::AtomicU64,
    staged: Mutex<Vec<StagedEntry>>,
    reaper_running: std::sync::atomic::AtomicBool,
    reaper_gen: std::sync::atomic::AtomicU64,
    reaper_stop: Mutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl ToolShared {
    pub fn new() -> Self {
        Self {
            recent: Mutex::new(HashMap::new()),
            recent_seq: std::sync::atomic::AtomicU64::new(0),
            staged: Mutex::new(Vec::new()),
            reaper_running: std::sync::atomic::AtomicBool::new(false),
            reaper_gen: std::sync::atomic::AtomicU64::new(0),
            reaper_stop: Mutex::new(None),
        }
    }

    fn remember(&self, fid: &str, parent_fid: &str, name: &str, dir: bool) {
        let mut map = self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = crate::journal::now_ms();
        let seq = self.recent_seq.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // 新增 key 且已满：先清过期，再按插入序淘汰最旧（更新已有 key 不触发淘汰）。
        if !map.contains_key(fid) && map.len() >= RECENT_MAX {
            map.retain(|_, v| now - v.at <= RECENT_TTL_MS);
            while map.len() >= RECENT_MAX {
                let oldest = map
                    .iter()
                    .min_by_key(|(_, v)| v.seq)
                    .map(|(k, _)| k.clone());
                match oldest {
                    Some(k) => {
                        map.remove(&k);
                    }
                    None => break,
                }
            }
        }
        let seq = match map.get(fid) {
            Some(existing) => existing.seq,
            None => seq,
        };
        map.insert(
            fid.to_string(),
            RecentObject { parent_fid: parent_fid.into(), name: name.into(), dir, at: now, seq },
        );
    }

    fn recall(&self, fid: &str) -> Option<RecentObject> {
        let mut map = self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let now = crate::journal::now_ms();
        match map.get(fid) {
            Some(v) if now - v.at <= RECENT_TTL_MS => Some(v.clone()),
            Some(_) => {
                map.remove(fid);
                None
            }
            None => None,
        }
    }

    pub fn forget_all(&self) {
        self.recent.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
    }

    /// 停止暂存目录回收循环（供 `AgentRuntime::shutdown` / `suspend_gateway` 调用）。
    pub fn shutdown_reaper(&self) {
        self.reaper_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(tx) = self
            .reaper_stop
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            let _ = tx.send(true);
        }
        self.reaper_running
            .store(false, std::sync::atomic::Ordering::SeqCst);
    }

    /// 注册暂存上传目录（A07/A08）：当任务全部完成、已取消或被移除时回收；失败期间保留以便重试。
    pub fn register_staged(self: &Arc<Self>, deps: Arc<dyn HostDeps>, task_ids: Vec<String>, dir: PathBuf) {
        let valid_dir = dir
            .parent()
            .and_then(|p| p.file_name())
            .is_some_and(|n| n == "agent-out");
        if !valid_dir {
            return;
        }
        {
            let mut list = self.staged.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            list.push(StagedEntry { task_ids, dir });
        }
        if tokio::runtime::Handle::try_current().is_err() {
            return;
        }
        if self
            .reaper_running
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        let my_gen = self
            .reaper_gen
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1;
        let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
        {
            let mut slot = self
                .reaper_stop
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(stop_tx);
        }
        let shared = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    _ = tokio::time::sleep(Duration::from_secs(5)) => {}
                }
                if *stop_rx.borrow() {
                    break;
                }
                let has_entries = !shared
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty();
                if has_entries {
                    let res = deps
                        .transfer_call(
                            "transfer.list",
                            &json!({ "_expectedSessionGeneration": deps.session_generation() }),
                        )
                        .await;
                    if let Ok(tasks_val) = res {
                        if let Some(arr) = tasks_val.as_array() {
                            let status_by_id: HashMap<&str, &str> = arr
                                .iter()
                                .filter_map(|t| {
                                    let id = t.get("id").and_then(|v| v.as_str())?;
                                    let st = t.get("status").and_then(|v| v.as_str()).unwrap_or("");
                                    Some((id, st))
                                })
                                .collect();
                            let mut ready_dirs: Vec<PathBuf> = Vec::new();
                            {
                                let mut list = shared
                                    .staged
                                    .lock()
                                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                                list.retain(|entry| {
                                    let all_finished = entry.task_ids.iter().all(|id| {
                                        matches!(
                                            status_by_id.get(id.as_str()).copied(),
                                            None | Some("done") | Some("canceled")
                                        )
                                    });
                                    if all_finished {
                                        ready_dirs.push(entry.dir.clone());
                                        false
                                    } else {
                                        true
                                    }
                                });
                            }
                            for d in ready_dirs {
                                if d.parent()
                                    .and_then(|p| p.file_name())
                                    .is_some_and(|n| n == "agent-out")
                                {
                                    let _ = tokio::fs::remove_dir_all(&d).await;
                                }
                            }
                        }
                    }
                }
                let list_empty = shared
                    .staged
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .is_empty();
                if list_empty {
                    break;
                }
            }
            if shared.reaper_gen.load(std::sync::atomic::Ordering::SeqCst) == my_gen {
                shared
                    .reaper_running
                    .store(false, std::sync::atomic::Ordering::SeqCst);
            }
        });
    }
}

/// 统一判定工具执行语义结果，供聊天轮次、事件流与操作日志消费（A13）。
pub fn classify_tool_outcome(payload: &Value) -> &'static str {
    if payload.get("executed").and_then(|v| v.as_bool()) == Some(false) {
        return "skipped";
    }
    if payload.get("partial").and_then(|v| v.as_bool()) == Some(true) {
        return "partial";
    }
    if payload.get("deleted_to_recycle").and_then(|v| v.as_bool()) == Some(false) {
        return "pending";
    }
    if payload.get("status").and_then(|v| v.as_str()) == Some("pending") {
        return "pending";
    }
    if payload
        .get("wait")
        .and_then(|w| w.get("done"))
        .and_then(|v| v.as_bool())
        == Some(false)
    {
        return "pending";
    }
    if payload.get("verified").and_then(|v| v.as_bool()) == Some(false)
        || payload.get("visible").and_then(|v| v.as_bool()) == Some(false)
    {
        return "pending";
    }
    "ok"
}

fn is_session_abort(e: &AgentToolError) -> bool {
    matches!(e.raw_code.as_deref(), Some("NEED_LOGIN" | "ABORTED"))
}

struct StagingDirGuard {
    dir: PathBuf,
    armed: bool,
}

impl StagingDirGuard {
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        if self.armed
            && self
                .dir
                .parent()
                .and_then(|p| p.file_name())
                .is_some_and(|n| n == "agent-out")
        {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn create_staging_dir(workdir: &std::path::Path) -> Result<StagingDirGuard, AgentToolError> {
    let base = workdir.join("agent-out");
    std::fs::create_dir_all(&base)
        .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法创建临时目录：{e}")))?;
    let stamp = format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        &uuid::Uuid::new_v4().to_string()[..8]
    );
    let dir = base.join(stamp);
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(&dir)
        .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法创建临时目录：{e}")))?;
    Ok(StagingDirGuard { dir, armed: true })
}

fn open_private_new_file(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn extract_local_refs(task: &Value) -> Vec<&str> {
    let mut out = Vec::new();
    for key in ["localPath", "local_path", "localDir", "local_dir"] {
        if let Some(path) = task
            .get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn check_transfer_task_local_scope(
    task: &Value,
    local_roots: &[LocalRoot],
    require_write: bool,
) -> Result<(), AgentToolError> {
    let refs = extract_local_refs(task);
    if refs.is_empty() {
        return Err(AgentToolError::new(
            AgentError::OutOfScope,
            "该传输任务不在授权目录范围内",
        ));
    }
    for path in refs {
        crate::policy::assert_local_path(path, local_roots, require_write, "localPath")?;
    }
    Ok(())
}

fn is_foreign_account_task(task: &Value) -> bool {
    task.get("accountMatch").and_then(Value::as_bool) == Some(false)
}

fn extract_remote_ref(task: &Value) -> Option<&str> {
    task.get("pdirFid")
        .or_else(|| task.get("pdir_fid"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| task.get("fid").and_then(|v| v.as_str()).filter(|s| !s.is_empty()))
}

impl Default for ToolShared {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// 输入辅助
// ---------------------------------------------------------------------------

pub fn require_string(v: &Value, label: &str, trim: bool) -> Result<String, AgentToolError> {
    let s = v
        .as_str()
        .ok_or_else(|| AgentToolError::new(AgentError::InvalidArg, format!("{label}必须是字符串")))?;
    let out = if trim { s.trim() } else { s };
    if out.is_empty() {
        return Err(AgentToolError::new(AgentError::InvalidArg, format!("{label}不能为空")));
    }
    Ok(out.to_string())
}

pub fn optional_string(v: &Value, label: &str) -> Result<Option<String>, AgentToolError> {
    if v.is_null() {
        return Ok(None);
    }
    if let Some(s) = v.as_str() {
        let t = s.trim();
        if t.is_empty() {
            return Ok(None);
        }
        return Ok(Some(t.to_string()));
    }
    Err(AgentToolError::new(AgentError::InvalidArg, format!("{label}必须是字符串")))
}

pub fn clamp_int(v: &Value, min: i64, max: i64, fallback: i64) -> i64 {
    let n = match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        _ => fallback as f64,
    };
    if !n.is_finite() {
        return fallback;
    }
    (n.trunc() as i64).clamp(min, max)
}

// ---------------------------------------------------------------------------
// 工具上下文
// ---------------------------------------------------------------------------

/// 工具执行环境：host 依赖 + 共享状态 + 当前授权范围。
pub struct ToolEnv {
    pub deps: Arc<dyn HostDeps>,
    pub shared: Arc<ToolShared>,
    pub scope: ScopeSnapshot,
    pub generation: u64,
    /// 单次工具调用内的 info 缓存（对应 qck opts.cache；不跨调用，避免写入后读到旧条目）。
    pub info_cache: Mutex<HashMap<String, Value>>,
    /// 单次工具调用内的目录列表缓存（同上）。
    pub list_cache: Mutex<HashMap<String, Value>>,
}

impl ToolEnv {
    async fn transfer_call(&self,method:&str,params:&Value)->Result<Value,AgentToolError> {
        let mut bound=if params.is_object(){params.clone()}else{json!({})};
        bound["_expectedSessionGeneration"]=json!(self.generation);
        self.deps.transfer_call(method,&bound).await
    }
    pub fn local_roots(&self) -> Vec<LocalRoot> {
        let mut roots: Vec<LocalRoot> = self
            .scope
            .local_write_roots
            .iter()
            .map(|p| LocalRoot { path: PathBuf::from(p), access: "rw" })
            .collect();
        for p in &self.scope.local_read_roots {
            if !self.scope.local_write_roots.contains(p) {
                roots.push(LocalRoot { path: PathBuf::from(p), access: "r" });
            }
        }
        roots
    }

    pub fn assert_writable(&self, what: &str) -> Result<(), AgentToolError> {
        if self.scope.write_mode != "scoped-write" {
            return Err(AgentToolError::new(
                AgentError::ReadOnly,
                format!("当前为只读模式，不能{what}"),
            )
            .with_hint("请在客户端「设置 → Agent 接入」把写入模式改为「授权目录内可写」"));
        }
        Ok(())
    }

    pub fn assert_deletable(&self) -> Result<(), AgentToolError> {
        self.assert_writable("删除文件")?;
        if !self.scope.allow_delete {
            return Err(AgentToolError::new(
                AgentError::ReadOnly,
                "当前未开启 Agent 删除权限，不能将网盘文件移入回收站",
            )
            .with_hint("如需允许 Agent 删除，请在客户端「设置 → Agent 接入」中开启「允许移入回收站」"));
        }
        Ok(())
    }

    /// 网盘范围校验：fid 命中授权根或其祖先链命中（按当前真实归属，不信任路径名）。
    pub async fn assert_remote_in_scope(&self, fid: &str) -> Result<String, AgentToolError> {
        let id = fid.trim();
        if id.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "fid 不能为空"));
        }
        if self.scope.remote_roots.is_empty() {
            return Err(AgentToolError::new(AgentError::OutOfScope, "尚未授权任何网盘目录")
                .with_hint("请在客户端「设置 → Agent 接入」添加授权目录"));
        }
        if self.scope.remote_roots.iter().any(|r| r == id) {
            return Ok(id.to_string());
        }
        // 向上遍历（带 cache）
        let mut current = id.to_string();
        for _ in 0..MAX_SCOPE_WALK {
            if current == ROOT_FID {
                break;
            }
            let info = self.safe_info(&current).await?;
            if info["_approximate"]==true {
                return Err(AgentToolError::new(AgentError::OutOfScope,"无法从服务端确认当前归属，近似记录不能授予权限").with_hint("请稍后重试，或用官方客户端核对目录归属"));
            }
            let parent = info.get("pdirFid").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if parent.is_empty() || parent == current {
                break;
            }
            if self.scope.remote_roots.iter().any(|r| r == &parent) {
                return Ok(id.to_string());
            }
            current = parent;
        }
        Err(AgentToolError::new(AgentError::OutOfScope, "该目录不在授权范围内").with_hint(format!(
            "已授权：{}",
            self.scope.remote_roots.join(", ")
        )))
    }

    /// 校验目标 fid 是授权根目录的严格后代（禁止对授权根目录本身进行重命名/移动/删除等变更）。
    pub async fn assert_remote_strict_descendant(&self, fid: &str, what: &str) -> Result<String, AgentToolError> {
        let id = self.assert_remote_in_scope(fid).await?;
        if self.scope.remote_roots.iter().any(|r| r == &id) {
            return Err(AgentToolError::new(
                AgentError::OutOfScope,
                format!("不能直接{what}授权根目录本身（{id}），仅允许操作其内部子项"),
            ));
        }
        Ok(id)
    }

    /// 多 fid 批量范围校验（共享 cache）。
    pub async fn assert_many_remote_in_scope(&self, fids: &[String]) -> Result<(), AgentToolError> {
        for f in fids {
            self.assert_remote_in_scope(f).await?;
        }
        Ok(())
    }

    /// 清除指定父目录在本次工具调用内的列表缓存（写入/移动后避免冲突预检命中陈旧页）。
    pub fn invalidate_list_cache(&self, parent: &str) {
        let prefix = format!("list:{parent}:");
        self.list_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|k, _| !k.starts_with(&prefix));
    }

    /// 带重试与兜底的 file_info（fid="0" 合成；transient 重试；recent 兜底）。
    pub async fn safe_info(&self, fid: &str) -> Result<Value, AgentToolError> {
        if fid == ROOT_FID {
            return Ok(json!({
                "fid": ROOT_FID, "name": "全部文件", "dir": true, "size": 0,
                "updatedAt": 0, "createdAt": 0, "category": 0, "ext": "", "pdirFid": "",
            }));
        }
        if let Some(cached) = self.info_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(fid) {
            return Ok(cached.clone());
        }
        let mut last_err: Option<AgentToolError> = None;
        for attempt in 0..3u32 {
            match self
                .deps
                .core_call(self.generation, "fs.info", &json!({ "fid": fid })).await
            {
                Ok(env) => {
                    // quark-core returns a FileItem directly; the historical qck host
                    // wraps it in {item}. Accept both, but never trust another fid.
                    let item=env.get("item").unwrap_or(&env);
                    if item["fid"].as_str()==Some(fid) {
                        self.info_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(fid.to_string(), item.clone());
                        return Ok(item.clone());
                    }
                    // 形状异常按 transient 处理
                    last_err = Some(AgentToolError::new(AgentError::Upstream, "info 响应形状异常"));
                }
                Err(e) => {
                    // 与 qck 一致：INVALID_ARG/NOT_FOUND/SERVER（含 biz 14001/21001）都按
                    // transient 处理——服务端对刚创建/刚删除对象的 info 有收敛窗口，
                    // 14001"Bad Parameter"正是"尚未收敛"。重试耗尽后才走 recent 兜底。
                    // 删除核对不走本函数（直接查 fs.info 判终态），互不影响。
                    let transient = matches!(e.code, AgentError::InvalidArg | AgentError::NotFound | AgentError::Upstream)
                        || e.raw_code
                            .as_deref()
                            .map(|c| c == "INVALID_ARG" || c == "NOT_FOUND" || c == "SERVER")
                            .unwrap_or(false);
                    if !transient {
                        return Err(e);
                    }
                    last_err = Some(e);
                }
            }
            tokio::time::sleep(Duration::from_millis(500 + attempt as u64 * 400)).await;
        }
        // recent 兜底：只信本进程成功写入产生的记录
        if let Some(rec) = self.shared.recall(fid) {
            return Ok(json!({
                "fid": fid, "name": rec.name, "dir": rec.dir, "size": 0, "sizeKnown": false,
                "updatedAt": 0, "createdAt": 0, "category": 0, "ext": "",
                "pdirFid": rec.parent_fid, "_approximate": true,
            }));
        }
        Err(last_err.unwrap_or_else(|| AgentToolError::new(AgentError::Upstream, "读取文件信息失败")))
    }

    /// 列目录（带 list cache key）。
    pub async fn list_dir_page(&self, parent: &str, page: i64, size: i64, use_cache: bool) -> Result<Value, AgentToolError> {
        let key = format!("list:{parent}:{page}:{size}");
        if use_cache {
            if let Some(c) = self.list_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key) {
                return Ok(c.clone());
            }
        }
        let res = self.deps.core_call(
            self.generation,
            "fs.list",
            &json!({ "pdirFid": parent, "page": page, "size": size }),
        ).await?;
        if use_cache {
            self.list_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(key, res.clone());
        }
        Ok(res)
    }

    /// 定位刚创建的子目录或文件（只接受 pdirFid 精确匹配且校验 dir == expect_dir）。
    pub async fn locate_child(
        &self,
        parent: &str,
        name: &str,
        expect_dir: bool,
        tries: i64,
    ) -> Option<Value> {
        let tries = tries.clamp(1, 10);
        for i in 0..tries {
            // 写入后必须新鲜读取：缓存可能仍是不含新条目的旧页
            if let Ok(page) = self.list_dir_page(parent, 1, MAX_PAGE_SIZE, false).await {
                if let Some(list) = page.get("list").and_then(|v| v.as_array()) {
                    for x in list {
                        if x.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) == expect_dir
                            && x.get("name").and_then(|v| v.as_str()) == Some(name)
                        {
                            return Some(x.clone());
                        }
                    }
                }
            }
            if let Ok(page) = self.deps.core_call(
                self.generation,
                "fs.search",
                &json!({ "keyword": name, "page": 1, "size": 50 }),
            ).await {
                if let Some(list) = page.get("list").and_then(|v| v.as_array()) {
                    for x in list {
                        // 只接受 pdirFid === parent 且 dir === expect_dir 精确匹配
                        if x.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) == expect_dir
                            && x.get("name").and_then(|v| v.as_str()) == Some(name)
                            && x.get("pdirFid").and_then(|v| v.as_str()) == Some(parent)
                        {
                            return Some(x.clone());
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(700 * (i as u64 + 1))).await;
        }
        None
    }

    /// 定位刚创建的子目录（只接受 pdirFid 精确匹配；对抗性审查实测过的 P0 约束）。
    pub async fn locate_child_dir(&self, parent: &str, name: &str, tries: i64) -> Option<Value> {
        self.locate_child(parent, name, true, tries).await
    }

    /// 目标目录同名冲突检测（A03：最多翻页扫描 50 页 = 10,000 条，复用 list_cache）。
    pub async fn find_name_conflict(
        &self,
        parent: &str,
        name: &str,
        exclude_fid: Option<&str>,
    ) -> Value {
        const MAX_CONFLICT_SCAN_PAGES: i64 = 50;
        let mut page = 1i64;
        loop {
            let res = match self.list_dir_page(parent, page, MAX_PAGE_SIZE, true).await {
                Ok(p) => p,
                Err(e) => {
                    return json!({
                        "conflict": false,
                        "existing_fid": null,
                        "fully_scanned": false,
                        "scan_error": e.message,
                    });
                }
            };
            let list = res.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            for x in &list {
                let same_name = x.get("name").and_then(|v| v.as_str()) == Some(name);
                let not_self = match exclude_fid {
                    Some(e) => x.get("fid").and_then(|v| v.as_str()) != Some(e),
                    None => true,
                };
                if same_name && not_self {
                    return json!({
                        "conflict": true,
                        "existing_fid": x.get("fid").cloned().unwrap_or(Value::Null),
                        "fully_scanned": true,
                    });
                }
            }
            let has_more = res.get("hasMore").and_then(|v| v.as_bool()).unwrap_or(false);
            if !has_more {
                return json!({ "conflict": false, "existing_fid": null, "fully_scanned": true });
            }
            if page >= MAX_CONFLICT_SCAN_PAGES {
                return json!({ "conflict": false, "existing_fid": null, "fully_scanned": false });
            }
            page += 1;
        }
    }

    /// 不能把条目移动到它自己或它的子目录中（沿 pdirFid 向上）。
    pub async fn assert_not_moving_into_itself(&self, fids: &[String], to_fid: &str) -> Result<(), AgentToolError> {
        let src: std::collections::HashSet<&String> = fids.iter().collect();
        let mut current = to_fid.to_string();
        for _ in 0..MAX_SCOPE_WALK {
            if src.contains(&current) {
                return Err(AgentToolError::new(
                    AgentError::InvalidArg,
                    "不能把条目移动到它自己或它的子目录中",
                ));
            }
            if current == ROOT_FID {
                return Ok(());
            }
            let info = self.safe_info(&current).await?;
            let parent = info.get("pdirFid").and_then(|v| v.as_str()).unwrap_or("");
            if parent.is_empty() || parent == current {
                return Ok(());
            }
            current = parent.to_string();
        }
        Ok(())
    }

    /// 等待传输任务到终态（400ms 轮询 transfer.list；遇到会话切换/错误立即中止，绝不死循环）。
    pub async fn wait_for_transfers(&self, ids: &[String], timeout_ms: u64) -> Value {
        if ids.is_empty() {
            return json!({ "done": true, "tasks": [] });
        }
        let timeout = timeout_ms.clamp(0, MAX_WAIT_MS);
        let start = std::time::Instant::now();
        loop {
            match self.transfer_call("transfer.list", &Value::Null).await {
                Ok(tasks) => {
                    let arr = tasks.as_array().cloned().unwrap_or_default();
                    let mut pending: Vec<String> = Vec::new();
                    let mut matched: Vec<Value> = Vec::new();
                    for id in ids {
                        if let Some(t) = arr.iter().find(|t| t.get("id").and_then(|v| v.as_str()) == Some(id.as_str())) {
                            matched.push(t.clone());
                            let st = t.get("status").and_then(|v| v.as_str()).unwrap_or("");
                            if !["done", "error", "canceled"].contains(&st) {
                                pending.push(id.clone());
                            }
                        } else {
                            pending.push(id.clone());
                        }
                    }
                    if pending.is_empty() {
                        return json!({ "done": true, "tasks": matched });
                    }
                    if start.elapsed().as_millis() as u64 >= timeout {
                        return json!({
                            "done": false, "timedOut": true, "tasks": matched, "pendingIds": pending,
                            "note": "等待超时：任务可能仍在后台执行，请稍后用 list_transfers 查询，不要重复提交",
                        });
                    }
                }
                Err(e) => {
                    return json!({
                        "done": false,
                        "aborted": true,
                        "error": e.to_json(),
                        "tasks": [],
                        "pendingIds": ids,
                        "note": format!("等待传输状态中断：{}", e.message),
                    });
                }
            }
            let elapsed = start.elapsed().as_millis() as u64;
            if elapsed >= timeout {
                return json!({
                    "done": false, "timedOut": true, "tasks": [], "pendingIds": ids,
                    "note": "等待超时：任务可能仍在后台执行，请稍后用 list_transfers 查询，不要重复提交",
                });
            }
            let remain = timeout - elapsed;
            tokio::time::sleep(Duration::from_millis(remain.min(400))).await;
        }
    }

    /// 序列化任务（兼容 camelCase 与 snake_case；丢弃上游 raw；eta=-1 表未知）。
    pub fn serialize_task(t: &Value) -> Value {
        let pick = |camel: &str, snake: &str, default: Value| {
            t.get(camel)
                .or_else(|| t.get(snake))
                .cloned()
                .unwrap_or(default)
        };
        json!({
            "id": t.get("id").cloned().unwrap_or(Value::Null),
            "kind": t.get("kind").cloned().unwrap_or(Value::Null),
            "name": t.get("name").cloned().unwrap_or(Value::Null),
            "size": t.get("size").cloned().unwrap_or(json!(0)),
            "transferred": t.get("transferred").cloned().unwrap_or(json!(0)),
            "status": t.get("status").cloned().unwrap_or(Value::Null),
            "error": t.get("error").cloned().unwrap_or(Value::Null),
            "errorCode": pick("errorCode", "error_code", Value::Null),
            "attempts": t.get("attempts").cloned().unwrap_or(json!(0)),
            "createdAt": pick("createdAt", "created_at", json!(0)),
            "updatedAt": pick("updatedAt", "updated_at", json!(0)),
            "fid": t.get("fid").cloned().unwrap_or(Value::Null),
            "pdirFid": pick("pdirFid", "pdir_fid", Value::Null),
            "speed": t.get("speed").cloned().unwrap_or(json!(0)),
            "eta": t.get("eta").cloned().unwrap_or(json!(-1)),
        })
    }

    /// 记录本进程成功写入的对象（范围校验过的 parent 由调用方保证）。
    pub fn remember_object(&self, fid: &str, parent_fid: &str, name: &str, dir: bool) {
        self.shared.remember(fid, parent_fid, name, dir);
    }

    /// 上传完成后的兜底定位（失败静默返回 None）。
    pub async fn remember_uploaded(&self, parent_fid: &str, name: &str) -> Option<Value> {
        if let Some(found) = self.locate_child(parent_fid, name, false, 4).await {
            let fid = found.get("fid").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !fid.is_empty() {
                self.remember_object(&fid, parent_fid, name, false);
                return Some(found);
            }
        }
        None
    }
}

/// 上游 core::Error → AgentToolError 归一化（透传已知语义）。
pub fn map_core_error(e: &crate::policy::AgentToolError) -> AgentToolError {
    e.clone()
}

/// 把 core_call 的 Result<Value, AgentToolError> 透传（host 已统一映射）。
pub fn upstream_passthrough(code: &str, message: &str, biz: Option<i64>) -> AgentToolError {
    let mut e = AgentToolError::from_upstream(code, message, None);
    if let Some(b) = biz {
        e.upstream_code = Some(Box::new(json!(b)));
    }
    e
}

/// 引用检查（保持 matches_remote_scope 被引用；范围链命中判定在 assert_remote_in_scope 内联实现，
/// 该函数保留供单测直接覆盖）。
pub fn scope_matches(fid: &str, ancestors: &[String], roots: &[String]) -> bool {
    matches_remote_scope(fid, ancestors, roots)
}


// ---------------------------------------------------------------------------
// 工具定义与分发
// ---------------------------------------------------------------------------

use crate::registry::{ToolDef, ToolRegistry, ToolResult};
use crate::journal::Journal;
use crate::plans::PlanStore;
use std::sync::Arc as StdArc;

/// 20 个工具（19 个对齐 qck + delete_entries）。
pub const TOOL_NAMES: [&str; 20] = [
    "drive_status", "list_dir", "search_files", "file_info", "tree_dir",
    "list_transfers", "read_text_file", "list_journal", "get_plan",
    "create_folder", "rename_entry", "move_entries", "copy_entries",
    "download_files", "upload_file", "save_text_file", "transfer_control",
    "plan_create", "plan_execute", "delete_entries",
];

fn schema(props: Value, required: &[&str]) -> Value {
    let mut obj = serde_json::Map::new();
    obj.insert("type".into(), json!("object"));
    obj.insert("properties".into(), props);
    obj.insert("additionalProperties".into(), json!(false));
    if !required.is_empty() {
        obj.insert("required".into(), json!(required));
    }
    Value::Object(obj)
}

/// 工具定义（OpenAI tools 参数形状）。
pub fn tool_defs() -> Vec<ToolDef> {
    let mut out = Vec::new();
    let s = |desc: &'static str, params: Value, write: bool, name: &'static str| ToolDef {
        name,
        description: desc,
        parameters: params,
        requires_write: write,
    };
    out.push(s("登录态、容量与 Agent 授权范围概览。", schema(json!({}), &[]), false, "drive_status"));
    out.push(s("分页列出网盘目录内容。", schema(json!({
        "pdir_fid": {"type": "string", "description": "目录 fid，省略用第一个授权根"},
        "page": {"type": "integer", "minimum": 1},
        "size": {"type": "integer", "minimum": 1, "maximum": 200},
        "cat": {"type": "string"}
    }), &[]), false, "list_dir"));
    out.push(s("按名称搜索网盘文件。", schema(json!({
        "keyword": {"type": "string"},
        "page": {"type": "integer", "minimum": 1},
        "size": {"type": "integer", "minimum": 1, "maximum": 200},
        "cat": {"type": "string"},
        "only_in_scope": {"type": "boolean"}
    }), &["keyword"]), false, "search_files"));
    out.push(s("读取单个文件或目录的元数据。", schema(json!({
        "fid": {"type": "string"}
    }), &["fid"]), false, "file_info"));
    out.push(s("递归枚举目录树（盘点用，有上限）。", schema(json!({
        "root_fid": {"type": "string"},
        "max_depth": {"type": "integer", "minimum": 1, "maximum": 8},
        "max_entries": {"type": "integer", "minimum": 1, "maximum": 2000},
        "include_dirs": {"type": "boolean"}
    }), &[]), false, "tree_dir"));
    out.push(s("查询传输队列（含 GUI 发起的任务）。", schema(json!({
        "task_ids": {"type": "array", "items": {"type": "string"}},
        "kind": {"type": "string"},
        "status": {"type": "string"},
        "limit": {"type": "integer", "minimum": 1, "maximum": 200}
    }), &[]), false, "list_transfers"));
    out.push(s("读取文本文件正文（下载到本地授权目录后读取）。", schema(json!({
        "fid": {"type": "string"},
        "path": {"type": "string"},
        "offset": {"type": "integer", "minimum": 0},
        "max_bytes": {"type": "integer", "minimum": 1, "maximum": 262144},
        "download_if_missing": {"type": "boolean"},
        "timeout_ms": {"type": "integer"}
    }), &[]), false, "read_text_file"));
    out.push(s("查询操作记录（已脱敏）。", schema(json!({
        "limit": {"type": "integer", "minimum": 1, "maximum": 100},
        "tool": {"type": "string"},
        "since": {"type": "integer"}
    }), &[]), false, "list_journal"));
    out.push(s("读取整理计划内容（支持 offset/limit 分页读取）。", schema(json!({
        "plan_id": {"type": "string"},
        "offset": {"type": "integer", "minimum": 0},
        "limit": {"type": "integer", "minimum": 1, "maximum": 200}
    }), &["plan_id"]), false, "get_plan"));
    out.push(s("新建文件夹（需授权目录内可写）。", schema(json!({
        "parent_fid": {"type": "string"},
        "name": {"type": "string"}
    }), &["name"]), true, "create_folder"));
    out.push(s("重命名文件或文件夹（含冲突预检与 dry_run）。", schema(json!({
        "fid": {"type": "string"},
        "name": {"type": "string"},
        "dry_run": {"type": "boolean"},
        "allow_conflict": {"type": "boolean"}
    }), &["fid", "name"]), true, "rename_entry"));
    out.push(s("移动条目（拒绝移入自身子目录）。", schema(json!({
        "fids": {"type": "array", "items": {"type": "string"}},
        "to_fid": {"type": "string"},
        "allow_conflict": {"type": "boolean"}
    }), &["fids", "to_fid"]), true, "move_entries"));
    out.push(s("复制条目（服务端异步）。", schema(json!({
        "fids": {"type": "array", "items": {"type": "string"}},
        "to_fid": {"type": "string"},
        "allow_conflict": {"type": "boolean"}
    }), &["fids", "to_fid"]), true, "copy_entries"));
    out.push(s("下载网盘文件到本地授权目录。", schema(json!({
        "fids": {"type": "array", "items": {"type": "string"}},
        "local_dir": {"type": "string"},
        "wait": {"type": "boolean"},
        "timeout_ms": {"type": "integer"}
    }), &["fids"]), true, "download_files"));
    out.push(s("上传本地文件到网盘目录。", schema(json!({
        "local_path": {"type": "string"},
        "pdir_fid": {"type": "string"},
        "name": {"type": "string"},
        "wait": {"type": "boolean"},
        "timeout_ms": {"type": "integer"}
    }), &["local_path"]), true, "upload_file"));
    out.push(s("把文本另存为网盘新文件（不覆盖原文件）。", schema(json!({
        "pdir_fid": {"type": "string"},
        "name": {"type": "string"},
        "text": {"type": "string"},
        "verify": {"type": "boolean"},
        "wait": {"type": "boolean"},
        "timeout_ms": {"type": "integer"}
    }), &["name", "text"]), true, "save_text_file"));
    out.push(s("暂停/继续/重试/取消传输任务（四种动作都需写权限）。", schema(json!({
        "task_id": {"type": "string"},
        "action": {"type": "string", "enum": ["pause", "resume", "retry", "cancel"]}
    }), &["task_id", "action"]), true, "transfer_control"));
    out.push(s("生成整理计划（只读扫描，执行需用户确认授权）。", schema(json!({
        "root_fid": {"type": "string"},
        "by": {"type": "string", "enum": ["ext", "category", "modified_month"]},
        "target_parent_fid": {"type": "string"},
        "ext_groups": {"type": "object"},
        "max_depth": {"type": "integer", "minimum": 1, "maximum": 8},
        "max_entries": {"type": "integer", "minimum": 1, "maximum": 2000},
        "include_subdirs": {"type": "boolean"}
    }), &[]), false, "plan_create"));
    out.push(s("执行已确认授权（revision + content_hash）的计划。", schema(json!({
        "plan_id": {"type": "string"},
        "revision": {"type": "integer"},
        "content_hash": {"type": "string"},
        "stop_on_error": {"type": "boolean"},
        "allow_conflict": {"type": "boolean"}
    }), &["plan_id", "revision", "content_hash"]), true, "plan_execute"));
    out.push(s("把网盘文件/文件夹移入回收站（可恢复）。需先 dry_run 确认目标，再带 confirm_names 执行。", schema(json!({
        "fids": {"type": "array", "items": {"type": "string"}, "minItems": 1, "maxItems": 50},
        "dry_run": {"type": "boolean"},
        "confirm_names": {"type": "array", "items": {"type": "string"}}
    }), &["fids"]), true, "delete_entries"));
    out
}

/// 工具注册表：持有宿主依赖、共享状态、journal 与计划仓库。
pub struct QuarkTools {
    pub deps: StdArc<dyn HostDeps>,
    pub shared: StdArc<ToolShared>,
    pub journal: StdArc<Journal>,
    pub plans: StdArc<PlanStore>,
}

impl QuarkTools {
    pub fn new(
        deps: StdArc<dyn HostDeps>,
        journal: StdArc<Journal>,
        plans: StdArc<PlanStore>,
    ) -> Self {
        Self { deps, shared: StdArc::new(ToolShared::new()), journal, plans }
    }

    fn env(&self, ctx: &crate::registry::ToolContext) -> ToolEnv {
        ToolEnv {
            deps: self.deps.clone(),
            shared: self.shared.clone(),
            scope: ctx.scope.clone(),
            generation: ctx.generation,
            info_cache: Mutex::new(HashMap::new()),
            list_cache: Mutex::new(HashMap::new()),
        }
    }

    /// 执行工具分发（统一审计由入口层 gateway/chat 经 summarize_args 完成，避免重复记账与正文落盘）。
    pub async fn execute(
        &self,
        ctx: &crate::registry::ToolContext,
        name: &str,
        args: &Value,
    ) -> ToolResult {
        let env = self.env(ctx);
        self.dispatch(&env, name, args).await
    }

    async fn dispatch(&self, env: &ToolEnv, name: &str, args: &Value) -> Result<Value, AgentToolError> {
        if !args.is_object() && !args.is_null() {
            return Err(AgentToolError::new(
                AgentError::InvalidArg,
                "工具参数必须是 JSON 对象",
            ));
        }
        let a = |k: &str| -> Value { args.get(k).cloned().unwrap_or(Value::Null) };
        match name {
            "drive_status" => self.tool_drive_status(env).await,
            "list_dir" => self.tool_list_dir(env, args, &a).await,
            "search_files" => self.tool_search_files(env, args, &a).await,
            "file_info" => self.tool_file_info(env, &a).await,
            "tree_dir" => self.tool_tree_dir(env, args, &a).await,
            "list_transfers" => self.tool_list_transfers(env, args, &a).await,
            "read_text_file" => self.tool_read_text_file(env, args, &a).await,
            "list_journal" => self.tool_list_journal(env, args, &a).await,
            "get_plan" => self.tool_get_plan(env, &a).await,
            "create_folder" => self.tool_create_folder(env, &a).await,
            "rename_entry" => self.tool_rename_entry(env, &a).await,
            "move_entries" => self.tool_move_entries(env, args, &a).await,
            "copy_entries" => self.tool_copy_entries(env, args, &a).await,
            "download_files" => self.tool_download_files(env, args, &a).await,
            "upload_file" => self.tool_upload_file(env, args, &a).await,
            "save_text_file" => self.tool_save_text_file(env, args, &a).await,
            "transfer_control" => self.tool_transfer_control(env, &a).await,
            "plan_create" => self.tool_plan_create(env, args, &a).await,
            "plan_execute" => self.tool_plan_execute(env, &a).await,
            "delete_entries" => self.tool_delete_entries(env, args, &a).await,
            _ => Err(AgentToolError::new(AgentError::InvalidArg, format!("未知工具：{name}"))),
        }
    }
}

impl ToolRegistry for QuarkTools {
    fn tools(&self) -> Vec<ToolDef> {
        tool_defs()
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a crate::registry::ToolContext,
        name: &'a str,
        args: &'a Value,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move { self.execute(ctx, name, args).await })
    }
}

