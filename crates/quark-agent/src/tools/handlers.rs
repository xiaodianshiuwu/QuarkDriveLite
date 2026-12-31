use super::*;

impl QuarkTools {
    // ---------------- 只读工具 ----------------

    pub(super) async fn tool_drive_status(&self, env: &ToolEnv) -> Result<Value, AgentToolError> {
        let status = env.deps.core_call(env.generation, "auth.status", &Value::Null).await?;
        let logged_in = status.get("loggedIn").and_then(|v| v.as_bool()).unwrap_or(false);
        let mut quota = json!({"total": -1, "used": -1, "free": -1});
        if logged_in {
            if let Ok(q) = env.deps.core_call(env.generation, "auth.quota", &Value::Null).await {
                quota = json!({
                    "total": q.get("total").cloned().unwrap_or(json!(-1)),
                    "used": q.get("used").cloned().unwrap_or(json!(-1)),
                    "free": q.get("free").cloned().unwrap_or(json!(-1)),
                });
            }
        }
        Ok(json!({
            "logged_in": logged_in,
            "expired": status.get("expired").and_then(|v| v.as_bool()).unwrap_or(false),
            "nickname": status.get("nickname").cloned().unwrap_or(json!("")),
            "member_label": status.get("memberLabel").cloned().unwrap_or(json!("")),
            "quota_bytes": quota,
            "agent": {
                "write_mode": env.scope.write_mode,
                "allow_delete": env.scope.allow_delete,
                "remote_roots": env.scope.remote_roots,
                "local_read_roots": env.scope.local_read_roots.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
                "local_write_roots": env.scope.local_write_roots.iter().map(|p| p.to_string_lossy().to_string()).collect::<Vec<_>>(),
            },
            "notes": [
                "容量字段为 -1 表示服务端未返回该数值。",
                "授权范围可在客户端「设置 → Agent 接入」中修改。"
            ]
        }))
    }

    pub(super) fn first_remote_root(env: &ToolEnv) -> Result<String, AgentToolError> {
        env.scope
            .remote_roots
            .first()
            .cloned()
            .ok_or_else(|| AgentToolError::new(AgentError::OutOfScope, "尚未授权任何网盘目录")
                .with_hint("请在客户端「设置 → Agent 接入」添加授权目录"))
    }

    pub(super) async fn tool_list_dir(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let parent = optional_string(&a("pdir_fid"), "pdir_fid")?
            .unwrap_or(Self::first_remote_root(env)?);
        let page = clamp_int(&a("page"), 1, 100_000, 1);
        let requested_size = clamp_int(&a("size"), 1, 100_000, 100);
        let size = requested_size.min(MAX_PAGE_SIZE);
        let mut params = json!({ "pdirFid": parent, "page": page, "size": size });
        if let Some(cat) = optional_string(&a("cat"), "cat")? {
            params["cat"] = json!(cat);
        }
        env.assert_remote_in_scope(&parent).await?;
        let res = env.deps.core_call(env.generation, "fs.list", &params).await?;
        let mut out = json!({
            "pdir_fid": parent,
            "list": res.get("list").cloned().unwrap_or(json!([])),
            "total": res.get("total").cloned().unwrap_or(json!(-1)),
            "page": res.get("page").cloned().unwrap_or(json!(page)),
            "size": res.get("size").cloned().unwrap_or(json!(size)),
            "hasMore": res.get("hasMore").cloned().unwrap_or(json!(false)),
            "truncated": requested_size > MAX_PAGE_SIZE,
        });
        if requested_size > MAX_PAGE_SIZE {
            out["truncation_note"] = json!(format!(
                "请求的 size={requested_size} 超过单页上限 {MAX_PAGE_SIZE}，已按 {MAX_PAGE_SIZE} 返回"
            ));
        }
        Ok(out)
    }

    pub(super) async fn tool_search_files(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        if env.scope.remote_roots.is_empty() {
            return Err(AgentToolError::new(AgentError::OutOfScope, "尚未授权任何网盘目录")
                .with_hint("请在客户端「设置 → Agent 接入」添加授权目录"));
        }
        let keyword = require_string(&a("keyword"), "keyword", true)?;
        let page = clamp_int(&a("page"), 1, 100_000, 1);
        let requested_size = clamp_int(&a("size"), 1, 100_000, 50);
        let size = requested_size.min(MAX_PAGE_SIZE);
        let mut params = json!({ "keyword": keyword, "page": page, "size": size });
        if let Some(cat) = optional_string(&a("cat"), "cat")? {
            params["cat"] = json!(cat);
        }
        let res = env.deps.core_call(env.generation, "fs.search", &params).await?;
        let mut list = res.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        // 强制按授权范围过滤（不允许调用方通过 only_in_scope=false 绕过作用域读取未授权目录文件名）。
        let mut kept = Vec::new();
        let mut skipped_out_of_scope = 0usize;
        let mut scope_check_errors = 0usize;
        for item in list.drain(..) {
            let owner = item
                .get("pdirFid")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| item.get("fid").and_then(|v| v.as_str()))
                .unwrap_or("");
            match env.assert_remote_in_scope(owner).await {
                Ok(_) => kept.push(item),
                Err(e) if is_session_abort(&e) => return Err(e),
                Err(e) if e.code == AgentError::OutOfScope => skipped_out_of_scope += 1,
                Err(_) => scope_check_errors += 1,
            }
        }
        let has_more = res.get("hasMore").and_then(|v| v.as_bool()).unwrap_or(false);
        let total: i64 = if page == 1 && !has_more && scope_check_errors == 0 {
            kept.len() as i64
        } else {
            -1
        };
        let requested_unscoped = a("only_in_scope").as_bool() == Some(false);
        let note = if total >= 0 {
            if requested_unscoped {
                "已强制按授权范围过滤（不允许绕过作用域）；仅返回授权目录内的匹配项。"
            } else {
                "已按授权范围过滤；仅返回授权目录内的匹配项。"
            }
        } else {
            "已按授权范围过滤；total=-1 表示跨页授权内总数未知。hasMore 来自全盘分页，即使当前页 count=0，后续页仍可能有授权内匹配项。"
        };
        Ok(json!({
            "keyword": keyword,
            "list": kept,
            "count": kept.len(),
            "total": total,
            "total_known": total >= 0,
            "filtered_out_on_page": skipped_out_of_scope,
            "scope_check_errors": scope_check_errors,
            "page": res.get("page").cloned().unwrap_or(json!(page)),
            "size": res.get("size").cloned().unwrap_or(json!(size)),
            "hasMore": has_more,
            "truncated": requested_size > MAX_PAGE_SIZE,
            "scope_filtered": true,
            "note": note,
        }))
    }

    pub(super) async fn tool_file_info(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let fid = require_string(&a("fid"), "fid", true)?;
        env.assert_remote_in_scope(&fid).await?;
        let item = env.safe_info(&fid).await?;
        Ok(json!({ "item": item }))
    }

    pub(super) async fn tool_tree_dir(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let root = optional_string(&a("root_fid"), "root_fid")?
            .unwrap_or(Self::first_remote_root(env)?);
        let max_depth = clamp_int(&a("max_depth"), 1, MAX_TREE_DEPTH, 3);
        let max_entries = clamp_int(&a("max_entries"), 1, MAX_TREE_ENTRIES as i64, 500) as usize;
        let include_dirs = a("include_dirs").as_bool().unwrap_or(false);
        env.assert_remote_in_scope(&root).await?;

        let mut out: Vec<Value> = Vec::new();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut scanned_dirs = 0usize;
        let mut incomplete_dirs = 0usize;
        let mut truncated = false;
        // dir_scan 与结果条目上限独立：1500 个空目录也不能绕过 1508 次列表请求的上限（规格实测）。
        let max_dir_scan = max_entries;
        let mut queue: std::collections::VecDeque<(String, i64, String)> = std::collections::VecDeque::new();
        queue.push_back((root.clone(), 0, String::new()));
        visited.insert(root.clone());
        'outer: while let Some((fid, depth, trail)) = queue.pop_front() {
            if scanned_dirs >= max_dir_scan {
                truncated = true;
                break;
            }
            scanned_dirs += 1;
            let mut page = 1i64;
            loop {
                let res = match env.list_dir_page(&fid, page, MAX_PAGE_SIZE, true).await {
                    Ok(v) => v,
                    Err(e) => {
                        return Err(e);
                    }
                };
                let list = res.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                for item in &list {
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");
                    let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false);
                    let rel = if trail.is_empty() {
                        name.to_string()
                    } else {
                        format!("{trail}/{name}")
                    };
                    if is_dir {
                        if include_dirs {
                            out.push(json!({
                                "fid": item.get("fid").cloned().unwrap_or(Value::Null),
                                "name": name, "dir": true, "size": 0,
                                "rel_path": rel, "depth": depth + 1,
                            }));
                            if out.len() >= max_entries {
                                truncated = true;
                                break 'outer;
                            }
                        }
                        let child = item.get("fid").and_then(|v| v.as_str()).unwrap_or("").to_string();
                        if depth + 1 < max_depth {
                            if !child.is_empty() && visited.insert(child.clone()) {
                                queue.push_back((child, depth + 1, rel));
                            }
                        } else {
                            // 深度到顶不入队：计数不受 include_dirs 影响（否则子目录被静默丢弃却报告完成）
                            incomplete_dirs += 1;
                        }
                    } else {
                        out.push(json!({
                            "fid": item.get("fid").cloned().unwrap_or(Value::Null),
                            "name": name, "dir": false,
                            "size": item.get("size").cloned().unwrap_or(json!(0)),
                            "sizeKnown": item.get("sizeKnown").cloned().unwrap_or(json!(false)),
                            "rel_path": rel, "depth": depth + 1,
                        }));
                        if out.len() >= max_entries {
                            truncated = true;
                            break 'outer;
                        }
                    }
                }
                let has_more = res.get("hasMore").and_then(|v| v.as_bool()).unwrap_or(false);
                if !has_more {
                    break;
                }
                if page >= 500 {
                    truncated = true;
                    break;
                }
                page += 1;
            }
        }
        Ok(json!({
            "root_fid": root,
            "max_depth": max_depth,
            "max_entries": max_entries,
            "entries": out,
            "count": out.len(),
            "scanned_dirs": scanned_dirs,
            "truncated": truncated,
            "incomplete_subtrees": incomplete_dirs,
            "note": if truncated {
                format!("已达到上限（条目 {max_entries} 或扫描目录 {max_dir_scan}），结果不完整；请缩小目录范围或提高 max_entries 后继续。")
            } else if incomplete_dirs > 0 {
                format!("有 {incomplete_dirs} 个子目录因达到深度上限未展开。")
            } else {
                "枚举完成。".to_string()
            },
        }))
    }

    pub(super) async fn tool_list_transfers(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let ids: Option<Vec<String>> = a("task_ids").as_array().map(|arr| {
            arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
        });
        let kind = optional_string(&a("kind"), "kind")?;
        let status = optional_string(&a("status"), "status")?;
        let tasks = env.transfer_call("transfer.list", &Value::Null).await?;
        let arr = tasks.as_array().cloned().unwrap_or_default();
        let local_roots = env.local_roots();
        let mut filtered: Vec<Value> = Vec::new();
        for t in arr {
            if is_foreign_account_task(&t) {
                continue;
            }
            if let Some(want) = &ids {
                if !want.iter().any(|id| t.get("id").and_then(|v| v.as_str()) == Some(id.as_str())) {
                    continue;
                }
            }
            if let Some(k) = &kind {
                if t.get("kind").and_then(|v| v.as_str()) != Some(k.as_str()) {
                    continue;
                }
            }
            if let Some(s) = &status {
                if t.get("status").and_then(|v| v.as_str()) != Some(s.as_str()) {
                    continue;
                }
            }
            // S01 + G20：fail-closed 范围核验——远程引用和本地路径只要存在就必须同时命中对应授权根，两者均缺失时拒绝
            let remote_ref = extract_remote_ref(&t);
            let local_refs = extract_local_refs(&t);
            if remote_ref.is_none() && local_refs.is_empty() {
                continue;
            }
            if let Some(rfid) = remote_ref {
                if env.scope.remote_roots.is_empty() || env.assert_remote_in_scope(rfid).await.is_err() {
                    continue;
                }
            }
            if !local_refs.is_empty()
                && check_transfer_task_local_scope(&t, &local_roots, false).is_err()
            {
                continue;
            }
            filtered.push(ToolEnv::serialize_task(&t));
        }
        let total = filtered.len();
        // 对齐 qck：limit 1..200 默认 100，取最近 limit 条；超出如实标记 truncated。
        let limit = clamp_int(&a("limit"), 1, 200, 100) as usize;
        let truncated = total > limit;
        let tasks_out: Vec<Value> = filtered.split_off(total.saturating_sub(limit.min(total)));
        Ok(json!({
            "tasks": tasks_out,
            "count": total.min(limit),
            "total": total,
            "truncated": truncated,
            "note": if truncated {
                format!("共 {total} 条，只返回最近 {limit} 条；请加 task_ids/kind/status 过滤。")
            } else {
                "任务 id 是查询过滤条件，不是入队凭证；入队请用 download_files/upload_file。".to_string()
            },
        }))
    }

    pub(super) async fn tool_read_text_file(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let fid = optional_string(&a("fid"), "fid")?;
        let explicit_path = optional_string(&a("path"), "path")?;
        let offset_val = a("offset");
        let offset: u64 = if offset_val.is_null() {
            0
        } else if let Some(n) = offset_val.as_u64() {
            n
        } else if let Some(n) = offset_val.as_i64() {
            if n < 0 {
                return Err(AgentToolError::new(AgentError::InvalidArg, "offset 不能为负数"));
            }
            n as u64
        } else {
            return Err(AgentToolError::new(AgentError::InvalidArg, "offset 必须是非负整数"));
        };
        let max_bytes = clamp_int(&a("max_bytes"), 1, MAX_TEXT_BYTES as i64, DEFAULT_TEXT_BYTES as i64) as usize;
        let download_if_missing = a("download_if_missing").as_bool().unwrap_or(true);
        let timeout_ms = clamp_int(&a("timeout_ms"), 0, MAX_WAIT_MS as i64, DEFAULT_WAIT_MS as i64) as u64;

        let is_explicit = explicit_path.is_some();
        let (path, name, total_bytes_meta, reused, digest_verified) = match (explicit_path, fid) {
            (Some(p), _) => {
                let real = crate::policy::assert_local_path(
                    &p,
                    &env.local_roots(),
                    false,
                    "path",
                )?;
                let name = real.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                (real, name, 0u64, false, false)
            }
            (None, Some(f)) => {
                env.assert_remote_in_scope(&f).await?;
                let info = env.safe_info(&f).await?;
                if info.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) {
                    return Err(AgentToolError::new(AgentError::InvalidArg, "不能读取文件夹的正文，请指定文件"));
                }
                let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let total = info.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
                // 绝不把不可信云端 info["name"] 直接拼接到工作目录（防路径穿越/任意本地文件读取）：
                // 优先复用传输队列中已完成、通过本地授权校验且仍与云端版本一致的 localPath (A09)。
                let mut verified_path: Option<(std::path::PathBuf, bool)> = None;
                let mut stale_cache_skipped = false;
                if let Ok(tasks) = env.transfer_call("transfer.list", &Value::Null).await {
                    if let Some(arr) = tasks.as_array() {
                        let local_roots = env.local_roots();
                        for t in arr.iter().rev() {
                            if is_foreign_account_task(t) {
                                continue;
                            }
                            if t.get("fid").and_then(|v| v.as_str()) == Some(f.as_str())
                                && t.get("kind").and_then(|v| v.as_str()) == Some("download")
                                && t.get("status").and_then(|v| v.as_str()) == Some("done")
                            {
                                if let Some(lp) = t.get("localPath").and_then(|v| v.as_str()) {
                                    if let Ok(real) = crate::policy::assert_local_path(lp, &local_roots, false, "localPath") {
                                        let (usable, dv) = is_cached_download_fresh_async(real.clone(), info.clone(), t.clone()).await;
                                        if usable {
                                            verified_path = Some((real, dv));
                                            break;
                                        }
                                        stale_cache_skipped = true;
                                    }
                                }
                            }
                        }
                    }
                }
                let (path, reused_flag, dv_flag) = if let Some((existing, dv)) = verified_path {
                    (existing, true, dv)
                } else {
                    if !download_if_missing {
                        if stale_cache_skipped {
                            return Err(AgentToolError::new(
                                AgentError::Conflict,
                                "本地已下载文件已过期或被本地修改，无法代表当前网盘正文",
                            )
                            .with_hint("请设置 download_if_missing=true 重新下载，或直接用 path 参数读取本地文件"));
                        }
                        return Err(AgentToolError::new(AgentError::NotFound, "本地尚未下载该文件")
                            .with_hint("请先调用 download_files，或设置 download_if_missing=true"));
                    }
                    // 下载写入用户工作目录并改动传输队列，必须要求写权限，禁止只读模式绕过。
                    env.assert_writable("下载网盘文件到本地工作目录")?;
                    let workdir = Self::resolve_work_dir(env, None)?;
                    let safe_name = Self::safe_download_name(&name, &f);
                    let size_known = info
                        .get("sizeKnown")
                        .and_then(|v| v.as_bool())
                        .unwrap_or_else(|| info.get("size").and_then(|v| v.as_u64()).is_some_and(|n| n > 0));
                    let size_val = if size_known {
                        info.get("size").and_then(|v| v.as_u64()).map(Value::from).unwrap_or(Value::Null)
                    } else {
                        Value::Null
                    };
                    let accepted = env.transfer_call(
                        "transfer.download",
                        &json!({
                            "fids": [f],
                            "localDir": workdir.to_string_lossy(),
                            "names": [safe_name],
                            "sizes": [size_val],
                            "sizeKnowns": [size_known],
                        }),
                    ).await?;
                    let ids: Vec<String> = accepted.as_array().map(|arr| {
                        arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
                    }).unwrap_or_default();
                    let waited = env.wait_for_transfers(&ids, timeout_ms).await;
                    if waited.get("aborted").and_then(|v| v.as_bool()) == Some(true) {
                        let err_obj = waited.get("error").unwrap_or(&Value::Null);
                        let code = err_obj.get("code").and_then(|v| v.as_str()).unwrap_or("ABORTED");
                        let msg = err_obj
                            .get("message")
                            .and_then(|v| v.as_str())
                            .unwrap_or("等待下载状态中断");
                        return Err(AgentToolError::from_upstream(code, msg, None));
                    }
                    if waited.get("done").and_then(|v| v.as_bool()) != Some(true) {
                        return Ok(json!({
                            "status": "pending",
                            "task_ids": ids,
                            "note": "下载尚未完成或超时；请用 list_transfers 查询，完成后再读取。",
                            "wait": waited,
                        }));
                    }
                    let tasks = waited.get("tasks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                    let failed = tasks.is_empty()
                        || tasks.iter().any(|t| t.get("status").and_then(|v| v.as_str()) != Some("done"));
                    if failed {
                        return Err(AgentToolError::new(AgentError::Upstream, "下载失败，无法读取正文")
                            .with_hint("请用 list_transfers 查看错误详情"));
                    }
                    let downloaded = tasks
                        .first()
                        .and_then(|t| t.get("localPath"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| AgentToolError::new(AgentError::Upstream, "下载完成但未返回本地路径"))?;
                    let real = crate::policy::assert_local_path(downloaded, &env.local_roots(), false, "localPath")?;
                    (real, false, false)
                };
                (path, name, total, reused_flag, dv_flag)
            }
            (None, None) => {
                return Err(AgentToolError::new(AgentError::InvalidArg, "必须提供 fid 或 path"));
            }
        };

        let mut out = read_text_at_offset(&path, offset, max_bytes)?;
        out["name"] = json!(name);
        out["source"] = json!(if is_explicit {
            "local_path"
        } else if reused {
            "cached_download"
        } else {
            "fresh_download"
        });
        out["digest_verified"] = json!(digest_verified);
        if total_bytes_meta > 0 {
            out["total_bytes"] = json!(total_bytes_meta.max(out.get("total_bytes").and_then(|v| v.as_u64()).unwrap_or(0)));
        }
        Ok(out)
    }

    pub(super) async fn tool_list_journal(&self, _env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let limit = clamp_int(&a("limit"), 1, 100, 30) as usize;
        let tool = optional_string(&a("tool"), "tool")?;
        let since_raw = a("since");
        let since = if since_raw.is_null() {
            None
        } else if let Some(n) = since_raw.as_i64() {
            if n < 0 {
                return Err(AgentToolError::new(AgentError::InvalidArg, "since 不能为负数"));
            }
            Some(n)
        } else if let Some(f) = since_raw.as_f64() {
            if !f.is_finite() || f < 0.0 || f > i64::MAX as f64 {
                return Err(AgentToolError::new(AgentError::InvalidArg, "since 必须是非负整数毫秒时间戳"));
            }
            Some(f.trunc() as i64)
        } else {
            return Err(AgentToolError::new(AgentError::InvalidArg, "since 必须是非负整数毫秒时间戳"));
        };
        let rows = self.journal.list_since(limit, tool.as_deref(), since);
        Ok(json!({
            "records": rows,
            "journal_file": self.journal.file().file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        }))
    }

    pub(super) async fn tool_get_plan(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let plan_id = require_string(&a("plan_id"), "plan_id", true)?;
        let offset = clamp_int(&a("offset"), 0, 100_000, 0) as usize;
        let limit = clamp_int(&a("limit"), 1, 200, 100) as usize;
        let (root_fid, target_parent_fid) = self.plans.scope_fids(&plan_id)?;
        env.assert_remote_in_scope(&root_fid).await?;
        if let Some(target_parent) = target_parent_fid {
            env.assert_remote_in_scope(&target_parent).await?;
        }
        let plan = self.plans.get_paged(&plan_id, offset, limit)?;
        Ok(json!({ "plan": plan }))
    }

    // ---------------- 写工具 ----------------

    pub(super) async fn tool_create_folder(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_writable("新建文件夹")?;
        let parent = optional_string(&a("parent_fid"), "parent_fid")?
            .unwrap_or(Self::first_remote_root(env)?);
        env.assert_remote_in_scope(&parent).await?;
        let name = require_string(&a("name"), "name", false)?;
        let accepted = env.deps.core_call(env.generation,
            "fs.mkdir",
            &json!({ "pdirFid": parent, "name": name }),
        ).await?;
        let created = env.locate_child_dir(&parent, &name, 4).await;
        if let Some(found) = &created {
            let fid = found.get("fid").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !fid.is_empty() {
                env.remember_object(&fid, &parent, &name, true);
            }
        }
        Ok(json!({
            "parent_fid": parent,
            "name": name,
            "accepted": true,
            "completed": accepted.get("done").and_then(|v| v.as_bool()).unwrap_or(false),
            "task_id": accepted.get("taskId").cloned().unwrap_or(Value::Null),
            "created_fid": created.as_ref().and_then(|c| c.get("fid")).cloned(),
            "visible": created.is_some(),
            "note": if created.is_some() {
                "created_fid 可直接作为上传/移动目标"
            } else {
                "请稍后用 list_dir 复核，不要重复创建。"
            },
        }))
    }

    pub(super) async fn tool_rename_entry(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let fid = require_string(&a("fid"), "fid", true)?;
        let name = require_string(&a("name"), "name", false)?;
        let allow_conflict = a("allow_conflict").as_bool().unwrap_or(false);
        let is_dry_run = a("dry_run").as_bool().unwrap_or(false);
        if !is_dry_run {
            env.assert_writable("重命名")?;
        }
        env.assert_remote_strict_descendant(&fid, "重命名").await?;
        let before = env.safe_info(&fid).await?;
        let parent = before
            .get("pdirFid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(ROOT_FID);
        // 防止通过只读 dry_run 探测未授权父目录中的兄弟文件名/FID
        env.assert_remote_in_scope(parent).await?;
        let conflict = env.find_name_conflict(parent, &name, Some(&fid)).await;
        if conflict.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false) && !allow_conflict {
            return Err(AgentToolError::new(AgentError::Conflict, "目标名称已存在")
                .with_hint("请换一个名称，或确认后传 allow_conflict=true"));
        }
        let fully_scanned = conflict.get("fully_scanned").and_then(|v| v.as_bool()).unwrap_or(true);
        if !fully_scanned && !allow_conflict && !is_dry_run {
            return Err(AgentToolError::new(
                AgentError::Conflict,
                "目标目录条目过多或读取失败，未能完成全量同名冲突预检",
            )
            .with_hint("确认无同名冲突后可传 allow_conflict=true"));
        }
        if is_dry_run {
            return Ok(json!({
                "dry_run": true,
                "fid": fid,
                "from": before.get("name").cloned(),
                "to": name,
                "conflicts": if conflict.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false) {
                    json!([{"existing_fid": conflict.get("existing_fid").cloned()}])
                } else {
                    json!([])
                },
                "conflict_check_incomplete": !fully_scanned,
            }));
        }
        env.assert_writable("重命名")?;
        let accepted = env.deps.core_call(env.generation, "fs.rename", &json!({ "fid": fid, "name": name })).await?;
        env.info_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        let after = env.safe_info(&fid).await.ok();
        let observed = after.as_ref().and_then(|x| x.get("name").and_then(|v| v.as_str())).map(|s| s.to_string());
        Ok(json!({
            "fid": fid,
            "requested_name": name,
            "before": before.get("name").cloned(),
            "observed_after": observed,
            "verified": observed.as_deref() == Some(name.as_str()),
            "accepted": true,
            "completed": accepted.get("done").and_then(|v| v.as_bool()).unwrap_or(false),
            "task_id": accepted.get("taskId").cloned().unwrap_or(Value::Null),
            "note": if observed.as_deref() == Some(name.as_str()) {
                "已核对一致"
            } else {
                "尚未在读取中观察到新名称；请稍后用 file_info 复核，不要重复提交。"
            },
        }))
    }

    async fn prepare_move_copy(
        &self,
        env: &ToolEnv,
        a: &(dyn Fn(&str) -> Value + Sync),
    ) -> Result<(Vec<(String, String, bool)>, String, Vec<Value>, Vec<Value>, bool, bool), AgentToolError> {
        env.assert_writable("移动文件")?;
        let fids: Vec<String> = a("fids")
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        if fids.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "fids 不能为空"));
        }
        let to_fid = require_string(&a("to_fid"), "to_fid", true)?;
        for fid in &fids {
            env.assert_remote_strict_descendant(fid, "移动或复制").await?;
        }
        env.assert_remote_in_scope(&to_fid).await?;
        let to_info = env.safe_info(&to_fid).await?;
        if !to_info.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) {
            return Err(AgentToolError::new(AgentError::InvalidArg, "目标 fid 不是文件夹，无法移动或复制至此"));
        }
        env.assert_not_moving_into_itself(&fids, &to_fid).await?;
        let mut pending: Vec<(String, String, bool)> = Vec::new();
        let mut already: Vec<Value> = Vec::new();
        let mut conflicts: Vec<Value> = Vec::new();
        let mut seen_targets: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        let mut fully_scanned = true;
        for fid in &fids {
            let info = env.safe_info(fid).await?;
            let parent = info.get("pdirFid").and_then(|v| v.as_str()).unwrap_or("");
            let name = info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let is_dir = info.get("dir").and_then(|v| v.as_bool()).unwrap_or(false);
            if parent == to_fid {
                already.push(json!({"fid": fid, "name": name}));
                continue;
            }
            let c = env.find_name_conflict(&to_fid, &name, None).await;
            if !c.get("fully_scanned").and_then(|v| v.as_bool()).unwrap_or(true) {
                fully_scanned = false;
            }
            if c.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false) {
                conflicts.push(json!({
                    "fid": fid, "name": name, "existing_fid": c.get("existing_fid").cloned(),
                }));
            } else if !seen_targets.insert((to_fid.clone(), name.clone())) {
                conflicts.push(json!({
                    "fid": fid, "name": name, "existing_fid": Value::Null,
                    "reason": "同批条目中存在同名冲突",
                }));
            }
            pending.push((fid.clone(), name, is_dir));
        }
        let all_already = pending.is_empty();
        Ok((pending, to_fid, already, conflicts, all_already, fully_scanned))
    }

    pub(super) async fn tool_move_entries(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let (pending, to_fid, already, conflicts, all_already, fully_scanned) = self.prepare_move_copy(env, a).await?;
        let allow_conflict = a("allow_conflict").as_bool().unwrap_or(false);
        if all_already {
            return Ok(json!({
                "executed": false, "to_fid": to_fid, "already_in_target": already, "conflicts": [],
                "note": "这些条目已经位于目标目录，无需移动。",
            }));
        }
        if (!conflicts.is_empty() || !fully_scanned) && !allow_conflict {
            return Ok(json!({
                "executed": false, "to_fid": to_fid, "conflicts": conflicts, "already_in_target": already,
                "conflict_check_incomplete": !fully_scanned,
                "note": if !fully_scanned {
                    "目标目录条目过多或列表读取失败，未完成全量冲突预检；确认后可传 allow_conflict=true。"
                } else {
                    "目标目录已存在同名项，未提交移动。请先重命名或改用其他目录。"
                },
            }));
        }
        let move_fids: Vec<String> = pending.iter().map(|(f, _, _)| f.clone()).collect();
        let accepted = env.deps.core_call(env.generation,
            "fs.move",
            &json!({ "fids": move_fids, "toFid": to_fid }),
        ).await?;
        env.invalidate_list_cache(&to_fid);
        for (fid, name, is_dir) in &pending {
            env.remember_object(fid, &to_fid, name, *is_dir);
        }
        Ok(json!({
            "executed": true, "fids": move_fids, "to_fid": to_fid, "conflicts": conflicts,
            "already_in_target": already,
            "accepted": true,
            "completed": accepted.get("done").and_then(|v| v.as_bool()).unwrap_or(false),
            "task_id": accepted.get("taskId").cloned().unwrap_or(Value::Null),
            "note": if accepted.get("taskId").is_some_and(|v| !v.is_null()) {
                "完成情况请另行确认，不要重复提交"
            } else {
                "可用 file_info 复核新的父目录"
            },
        }))
    }

    pub(super) async fn tool_copy_entries(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let (pending, to_fid, already, conflicts, all_already, fully_scanned) = self.prepare_move_copy(env, a).await?;
        let allow_conflict = a("allow_conflict").as_bool().unwrap_or(false);
        if all_already {
            return Ok(json!({
                "executed": false, "to_fid": to_fid, "already_in_target": already, "conflicts": [],
                "note": "这些条目已经位于目标目录。",
            }));
        }
        if (!conflicts.is_empty() || !fully_scanned) && !allow_conflict {
            return Ok(json!({
                "executed": false, "to_fid": to_fid, "conflicts": conflicts,
                "conflict_check_incomplete": !fully_scanned,
                "note": if !fully_scanned {
                    "目标目录条目过多或列表读取失败，未完成全量冲突预检；确认后可传 allow_conflict=true。"
                } else {
                    "目标目录已存在同名项，未提交复制。"
                },
            }));
        }
        let copy_fids: Vec<String> = pending.iter().map(|(f, _, _)| f.clone()).collect();
        let accepted = env.deps.core_call(env.generation,
            "fs.copy",
            &json!({ "fids": copy_fids, "toFid": to_fid }),
        ).await?;
        Ok(json!({
            "executed": true, "fids": copy_fids, "to_fid": to_fid,
            "already_in_target": already,
            "accepted": true,
            "completed": accepted.get("done").and_then(|v| v.as_bool()).unwrap_or(false),
            "task_id": accepted.get("taskId").cloned().unwrap_or(Value::Null),
            "note": "复制可能异步完成；请稍后用 list_dir 确认结果，不要重复提交。",
        }))
    }

    pub(super) async fn tool_download_files(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_writable("下载文件")?;
        let fids: Vec<String> = a("fids")
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        if fids.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "fids 不能为空"));
        }
        env.assert_many_remote_in_scope(&fids).await?;
        let explicit = optional_string(&a("local_dir"), "local_dir")?;
        let dir = Self::resolve_work_dir(env, explicit.as_deref())?;
        let mut names: Vec<String> = Vec::new();
        let mut sizes: Vec<Value> = Vec::new();
        let mut size_knowns: Vec<bool> = Vec::new();
        for fid in &fids {
            let info = env.safe_info(fid).await?;
            if info.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) {
                return Err(AgentToolError::new(AgentError::InvalidArg, "暂不支持下载整个文件夹，请指定文件"));
            }
            let raw_name = info.get("name").and_then(|v| v.as_str()).unwrap_or("");
            names.push(Self::safe_download_name(raw_name, fid));
            let size_known = info
                .get("sizeKnown")
                .and_then(|v| v.as_bool())
                .unwrap_or_else(|| info.get("size").and_then(|v| v.as_u64()).is_some_and(|n| n > 0));
            let size_val = if size_known {
                info.get("size").and_then(|v| v.as_u64()).map(Value::from).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            sizes.push(size_val);
            size_knowns.push(size_known);
        }
        let accepted = env.transfer_call(
            "transfer.download",
            &json!({
                "fids": fids,
                "localDir": dir.to_string_lossy(),
                "names": names,
                "sizes": sizes,
                "sizeKnowns": size_knowns,
            }),
        ).await?;
        let task_ids: Vec<String> = accepted.as_array().map(|arr| {
            arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
        }).unwrap_or_default();
        let wait = a("wait").as_bool().unwrap_or(false);
        let mut out = json!({
            "task_ids": task_ids, "local_dir": dir.to_string_lossy(), "fids": fids, "names": names,
            "note": "已入队。请用 list_transfers 查询进度，完成后用 read_text_file 读取。",
        });
        if wait {
            let timeout = clamp_int(&a("timeout_ms"), 0, MAX_WAIT_MS as i64, DEFAULT_WAIT_MS as i64) as u64;
            out["wait"] = env.wait_for_transfers(&task_ids, timeout).await;
        }
        Ok(out)
    }

    fn safe_download_name(raw: &str, fid: &str) -> String {
        let leaf = raw.replace(['/', '\\', '\0'], "_").trim().to_string();
        if leaf.is_empty() || leaf == "." || leaf == ".." {
            format!("file-{fid}")
        } else {
            leaf
        }
    }

    fn resolve_work_dir(env: &ToolEnv, explicit: Option<&str>) -> Result<std::path::PathBuf, AgentToolError> {
        let roots = env.local_roots();
        if let Some(dir) = explicit {
            return crate::policy::assert_local_path(dir, &roots, true, "local_dir");
        }
        // 优先下载目录设置；必须通过严格本地范围校验（qck 曾因只比前缀被符号链接绕过）
        let setting = env.deps.download_dir();
        if !setting.is_empty() {
            if let Ok(real) = crate::policy::assert_local_path(&setting, &roots, true, "下载目录") {
                return Ok(real);
            }
        }
        // 所有分支均须经过 assert_local_path 校验，防止配置中的符号链接或含 .. 的根绕过。
        for root in &env.scope.local_write_roots {
            if let Some(s) = root.to_str() {
                if let Ok(real) = crate::policy::assert_local_path(s, &roots, true, "工作目录") {
                    return Ok(real);
                }
            }
        }
        Err(AgentToolError::new(AgentError::OutOfScope, "尚未授权任何可写的本地目录")
            .with_hint("请在客户端「设置 → Agent 接入」添加可写目录"))
    }

    fn sanitize_upload_name(name: &str) -> Result<(), AgentToolError> {
        let bad = name.contains('/') || name.contains('\\') || name == "." || name == "..";
        if bad {
            return Err(AgentToolError::new(
                AgentError::InvalidArg,
                "name 只能是文件名，不能包含路径分隔符或为 . / ..",
            ));
        }
        Ok(())
    }

    pub(super) async fn tool_upload_file(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_writable("上传文件")?;
        let local_path = require_string(&a("local_path"), "local_path", true)?;
        let real = crate::policy::assert_local_path(&local_path, &env.local_roots(), false, "local_path")?;
        let meta = std::fs::metadata(&real)
            .map_err(|_| AgentToolError::new(AgentError::NotFound, format!("本地文件不存在：{}", real.display())))?;
        if !meta.is_file() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "local_path 必须是文件"));
        }
        let target = optional_string(&a("pdir_fid"), "pdir_fid")?.unwrap_or(Self::first_remote_root(env)?);
        env.assert_remote_in_scope(&target).await?;
        let base_name = real.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let desired = match optional_string(&a("name"), "name")? {
            Some(n) => n,
            None => base_name.clone(),
        };
        Self::sanitize_upload_name(&desired)?;
        // 改名上传：先在工作目录 agent-out/<stamp>/ 下 staging 副本（0700/0600）
        let mut staged: Option<std::path::PathBuf> = None;
        let mut staged_guard: Option<StagingDirGuard> = None;
        let upload_path = if desired == base_name {
            real.clone()
        } else {
            let workdir = Self::resolve_work_dir(env, None)?;
            let guard = create_staging_dir(&workdir)?;
            let dst = guard.dir.join(&desired);
            crate::policy::assert_local_path(&dst.to_string_lossy(), &env.local_roots(), true, "staged")?;
            let src_path = real.clone();
            let dst_path = dst.clone();
            tokio::task::spawn_blocking(move || -> Result<(), AgentToolError> {
                let mut src_file = std::fs::File::open(&src_path)
                    .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法读取上传源文件：{e}")))?;
                let mut dst_file = open_private_new_file(&dst_path)
                    .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法创建上传副本：{e}")))?;
                std::io::copy(&mut src_file, &mut dst_file)
                    .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法创建上传副本：{e}")))?;
                Ok(())
            })
            .await
            .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法创建上传副本：{e}")))??;
            staged = Some(dst.clone());
            staged_guard = Some(guard);
            dst
        };
        let conflict = env.find_name_conflict(&target, &desired, None).await;
        let accepted = env.transfer_call(
            "transfer.upload",
            &json!({ "localPaths": [upload_path.to_string_lossy()], "pdirFid": target }),
        ).await?;
        let task_ids: Vec<String> = accepted.as_array().map(|arr| {
            arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
        }).unwrap_or_default();
        if !task_ids.is_empty() {
            if let Some(g) = staged_guard.as_mut() {
                g.disarm();
            }
        }
        let wait = a("wait").as_bool().unwrap_or(false);
        let mut out = json!({
            "task_ids": task_ids, "pdir_fid": target, "name": desired,
            "source_path": real.to_string_lossy(),
            "staged_path": staged.as_ref().map(|p| p.to_string_lossy().to_string()),
            "existing_name_conflict": conflict.get("conflict").cloned().unwrap_or(json!(false)),
            "conflict_check_complete": conflict.get("fully_scanned").cloned().unwrap_or(json!(true)),
            "conflict_detail": if conflict.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false) {
                json!({"existing_fid": conflict.get("existing_fid").cloned(), "fully_scanned": conflict.get("fully_scanned").cloned()})
            } else {
                Value::Null
            },
            "note": "已入队。原文件不会被覆盖。",
        });
        if wait {
            let timeout = clamp_int(&a("timeout_ms"), 0, MAX_WAIT_MS as i64, DEFAULT_WAIT_MS as i64) as u64;
            let waited = env.wait_for_transfers(&task_ids, timeout).await;
            let tasks = waited.get("tasks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            let all_done = !tasks.is_empty() && tasks.iter().all(|t| t.get("status").and_then(|v| v.as_str()) == Some("done"));
            if all_done {
                env.remember_uploaded(&target, &desired).await;
            }
            // A07：只有全部任务都成功完成后才立刻清理暂存副本；失败/取消/超时保留以便重试。
            let mut cleaned = false;
            if all_done {
                if let Some(st) = &staged {
                    if let Some(dir) = st.parent() {
                        let ok = dir.parent().and_then(|p| p.file_name()).map(|n| n == "agent-out").unwrap_or(false);
                        if ok {
                            cleaned = std::fs::remove_dir_all(dir).is_ok();
                        }
                    }
                }
                if cleaned {
                    out["staged_path"] = Value::Null;
                }
            } else if let Some(dir) = staged.as_ref().and_then(|p| p.parent()) {
                if !task_ids.is_empty() {
                    env.shared.register_staged(env.deps.clone(), task_ids.clone(), dir.to_path_buf());
                    out["note"] = json!("上传未完成，暂存副本已保留以支持重试；任务完成或被移除后将自动清理。");
                }
            }
            out["staged_cleaned"] = json!(cleaned);
            out["wait"] = waited;
        } else if let Some(dir) = staged.as_ref().and_then(|p| p.parent()) {
            if !task_ids.is_empty() {
                env.shared.register_staged(env.deps.clone(), task_ids.clone(), dir.to_path_buf());
            }
        }
        Ok(out)
    }

    pub(super) async fn tool_save_text_file(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_writable("保存文件")?;
        let name = require_string(&a("name"), "name", false)?;
        Self::sanitize_upload_name(&name)?;
        let text = a("text");
        let text = text
            .as_str()
            .ok_or_else(|| AgentToolError::new(AgentError::InvalidArg, "text 必须是字符串"))?;
        if text.len() > MAX_TEXT_BYTES {
            return Err(AgentToolError::new(
                AgentError::Limit,
                format!("文本超过 {} KiB 上限", MAX_TEXT_BYTES / 1024),
            ));
        }
        let target = optional_string(&a("pdir_fid"), "pdir_fid")?.unwrap_or(Self::first_remote_root(env)?);
        env.assert_remote_in_scope(&target).await?;
        let workdir = Self::resolve_work_dir(env, None)?;
        let mut staged_guard = create_staging_dir(&workdir)?;
        let dir = staged_guard.dir.clone();
        // 文件名必须与网盘目标名完全一致（传输层以 basename 作为网盘文件名；用目录去重）
        let local_path = dir.join(&name);
        crate::policy::assert_local_path(&local_path.to_string_lossy(), &env.local_roots(), true, "local_path")?;
        {
            use std::io::Write;
            let mut f = open_private_new_file(&local_path)
                .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法写入本地文件：{e}")))?;
            f.write_all(text.as_bytes())
                .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法写入本地文件：{e}")))?;
        }
        let local_hash = crate::policy::sha256_hex(text);
        let conflict = env.find_name_conflict(&target, &name, None).await;
        let accepted = env.transfer_call(
            "transfer.upload",
            &json!({ "localPaths": [local_path.to_string_lossy()], "pdirFid": target }),
        ).await?;
        let task_ids: Vec<String> = accepted.as_array().map(|arr| {
            arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect()
        }).unwrap_or_default();
        if !task_ids.is_empty() {
            staged_guard.disarm();
        }
        let verify = a("verify").as_bool().unwrap_or(false);
        let explicit_wait = a("wait").as_bool();
        let wait = explicit_wait.unwrap_or(verify);
        let mut out = json!({
            "task_ids": task_ids, "pdir_fid": target, "name": name,
            "local_path": local_path.to_string_lossy(), "bytes": text.len(),
            "local_sha256": local_hash,
            "existing_name_conflict": conflict.get("conflict").cloned().unwrap_or(json!(false)),
            "conflict_check_complete": conflict.get("fully_scanned").cloned().unwrap_or(json!(true)),
            "note": "已入队。原文件不会被覆盖。",
        });
        if !wait {
            if verify && explicit_wait == Some(false) {
                out["verification"] = json!({
                    "status": "skipped",
                    "note": "wait=false，未等待上传完成，未执行回读校验",
                });
            }
            if !task_ids.is_empty() {
                env.shared.register_staged(env.deps.clone(), task_ids.clone(), dir);
            }
            return Ok(out);
        }
        let timeout = clamp_int(&a("timeout_ms"), 0, MAX_WAIT_MS as i64, DEFAULT_WAIT_MS as i64) as u64;
        let waited = env.wait_for_transfers(&task_ids, timeout).await;
        let tasks = waited.get("tasks").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let all_done = !tasks.is_empty() && tasks.iter().all(|t| t.get("status").and_then(|v| v.as_str()) == Some("done"));
        if !all_done {
            out["wait"] = waited;
            out["staged_cleaned"] = json!(false);
            if !task_ids.is_empty() {
                env.shared.register_staged(env.deps.clone(), task_ids.clone(), dir);
                out["note"] = json!("上传未完成，暂存副本已保留以支持重试；任务完成或被移除后将自动清理。");
            }
            return Ok(out);
        }
        env.remember_uploaded(&target, &name).await;
        // 上传全部完成后清理暂存目录，避免 agent-out 无限堆积敏感文本
        let cleaned = std::fs::remove_dir_all(&dir).is_ok();
        out["staged_cleaned"] = json!(cleaned);
        out["wait"] = waited;
        if verify {
            out["verification"] = Self::verify_remote_visibility(env, &target, &name, &out["local_sha256"]).await;
        }
        Ok(out)
    }

    async fn verify_remote_visibility(env: &ToolEnv, target: &str, name: &str, local_sha: &Value) -> Value {
        match env.list_dir_page(target, 1, MAX_PAGE_SIZE, false).await {
            Ok(page) => {
                let list = page.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                if let Some(found) = list.iter().find(|x| x.get("name").and_then(|v| v.as_str()) == Some(name)) {
                    json!({
                        "status": "visible",
                        "fid": found.get("fid").cloned(),
                        "size": found.get("size").cloned(),
                        "local_sha256": local_sha,
                        "note": "已确认同名文件可见。大小为服务端元数据，如需证明内容一致，请下载回读后比较哈希。",
                    })
                } else {
                    json!({
                        "status": "unknown",
                        "note": "上传后在目标目录首页未找到同名文件，无法确认结果（可能在其他页）。",
                    })
                }
            }
            Err(e) => json!({
                "status": "unknown",
                "note": format!("回读校验失败：{}", e.message),
            }),
        }
    }

    pub(super) async fn tool_transfer_control(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let task_id = require_string(&a("task_id"), "task_id", true)?;
        let action = require_string(&a("action"), "action", true)?;
        // 显式白名单：inputSchema 的 enum 不被执行（项目无 JSON Schema 校验器）；
        // 历史上 action:"clear" 会删掉用户已结束的传输记录（写操作绕过只读检查）。
        let allowed = ["pause", "resume", "retry", "cancel"];
        if !allowed.contains(&action.as_str()) {
            return Err(AgentToolError::new(
                AgentError::InvalidArg,
                format!("action 只能是 pause/resume/retry/cancel，收到 {action}"),
            ));
        }
        let tasks = env.transfer_call("transfer.list", &Value::Null).await?;
        let arr = tasks.as_array().cloned().unwrap_or_default();
        let before = arr
            .iter()
            .find(|t| t.get("id").and_then(|v| v.as_str()) == Some(task_id.as_str()))
            .cloned()
            .ok_or_else(|| AgentToolError::new(AgentError::NotFound, "未找到该传输任务"))?;
        // 四种动作全部要求写权限：cancel 会删临时文件、中断用户自己的上传。
        env.assert_writable("控制传输任务")?;
        if is_foreign_account_task(&before) {
            return Err(AgentToolError::new(
                AgentError::OutOfScope,
                "该传输任务属于其他登录会话，当前账号无权操作",
            ));
        }
        // S01 + G20：fail-closed 范围核验——远程引用和本地路径只要存在就必须同时校验；
        // 下载任务写入本地路径，必须要求可写（rw）授权根覆盖，禁止通过远端引用跳过本地授权检查。
        let remote_ref = extract_remote_ref(&before);
        let local_refs = extract_local_refs(&before);
        if remote_ref.is_none() && local_refs.is_empty() {
            return Err(AgentToolError::new(AgentError::OutOfScope, "该传输任务不在授权目录范围内"));
        }
        if let Some(rfid) = remote_ref {
            if env.scope.remote_roots.is_empty() {
                return Err(AgentToolError::new(AgentError::OutOfScope, "尚未授权任何网盘目录"));
            }
            env.assert_remote_in_scope(rfid).await?;
        }
        if !local_refs.is_empty() {
            let require_write = before.get("kind").and_then(|v| v.as_str()) == Some("download");
            check_transfer_task_local_scope(&before, &env.local_roots(), require_write)?;
        }
        env.transfer_call(&format!("transfer.{action}"), &json!({ "id": task_id })).await?;
        let after = env
            .transfer_call("transfer.list", &Value::Null).await
            .ok()
            .and_then(|v| {
                v.as_array().cloned().unwrap_or_default().into_iter()
                    .find(|t| t.get("id").and_then(|x| x.as_str()) == Some(task_id.as_str()))
            });
        Ok(json!({
            "task_id": task_id,
            "action": action,
            "status_before": before.get("status").cloned().unwrap_or(Value::Null),
            "task": after.as_ref().map(ToolEnv::serialize_task),
            "note": "状态变更可能异步生效，请用 list_transfers 复核。",
        }))
    }
}

