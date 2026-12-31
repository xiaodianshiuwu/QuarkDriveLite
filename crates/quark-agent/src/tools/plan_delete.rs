use super::*;

// ---------------------------------------------------------------------------
// 计划工具与删除工具（批量改动 / 删除）
// ---------------------------------------------------------------------------

const DEFAULT_EXT_GROUPS: [(&str, &[&str]); 6] = [
    ("图片", &["jpg", "jpeg", "png", "gif", "webp", "bmp", "heic", "heif", "tif", "tiff", "svg", "raw"]),
    ("视频", &["mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "ts", "m4v", "mpg", "mpeg", "rmvb"]),
    ("音频", &["mp3", "flac", "wav", "aac", "m4a", "ogg", "wma", "ape", "opus"]),
    ("文档", &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "md", "csv", "rtf", "odt", "ods", "odp", "json", "xml", "yml", "yaml"]),
    ("压缩包", &["zip", "rar", "7z", "tar", "gz", "bz2", "xz", "zst"]),
    ("程序", &["exe", "dmg", "pkg", "apk", "deb", "rpm", "msi", "appimage", "iso"]),
];

fn build_group_rules(custom: &std::collections::HashMap<String, Vec<String>>) -> Vec<(String, Vec<String>)> {
    let mut out: Vec<(String, Vec<String>)> = Vec::with_capacity(custom.len() + DEFAULT_EXT_GROUPS.len());
    let mut custom_entries: Vec<(&String, &Vec<String>)> = custom.iter().collect();
    custom_entries.sort_by(|a, b| a.0.cmp(b.0));
    for (name, list) in custom_entries {
        out.push((name.clone(), list.clone()));
    }
    for (name, list) in DEFAULT_EXT_GROUPS {
        if !custom.contains_key(name) {
            out.push((name.to_string(), list.iter().map(|s| s.to_string()).collect()));
        }
    }
    out
}

fn group_of(file: &Value, by: &str, group_rules: &[(String, Vec<String>)]) -> String {
    match by {
        "category" => {
            let cat = file.get("category").and_then(|v| v.as_i64()).unwrap_or(0);
            match cat {
                1 => "视频".into(),
                2 => "图片".into(),
                3 => "文档".into(),
                4 => "音频".into(),
                5 => "压缩包".into(),
                6 => "程序".into(),
                _ => "其他".into(),
            }
        }
        "modified_month" => {
            let updated = file.get("updatedAt").and_then(|v| v.as_i64()).unwrap_or(0);
            if updated <= 0 {
                "未知时间".into()
            } else {
                let secs = updated / 1000;
                let dt = time_from_unix(secs);
                format!("{:04}-{:02}", dt.0, dt.1)
            }
        }
        _ => {
            let mut ext = file
                .get("ext")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim()
                .trim_start_matches('.')
                .to_lowercase();
            if ext.is_empty() {
                if let Some(name) = file.get("name").and_then(|v| v.as_str()) {
                    if let Some((_, suffix)) = name.trim().rsplit_once('.') {
                        let cand = suffix.trim().to_lowercase();
                        if !cand.is_empty() && !cand.contains(['/', '\\']) {
                            ext = cand;
                        }
                    }
                }
            }
            if !ext.is_empty() {
                for (name, list) in group_rules {
                    if list.iter().any(|e| e == &ext) {
                        return name.clone();
                    }
                }
            }
            "其他".into()
        }
    }
}

/// Unix 秒 → (年, 月)（UTC；仅用于分组命名）。
fn time_from_unix(secs: i64) -> (i64, i64) {
    // 简化公历换算（1970-2100 范围足够）
    let days = secs.div_euclid(86_400);
    let mut year = 1970i64;
    let mut remaining = days;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let days_in_year = if leap { 366 } else { 365 };
        if remaining < days_in_year {
            break;
        }
        remaining -= days_in_year;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let month_days = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for m in month_days {
        if remaining < m {
            break;
        }
        remaining -= m;
        month += 1;
    }
    (year, month)
}

fn parse_ext_groups(v: &Value) -> std::collections::HashMap<String, Vec<String>> {
    let mut out = std::collections::HashMap::new();
    if let Some(obj) = v.as_object() {
        for (name, list) in obj {
            if name.is_empty() || name.chars().count() > 40 {
                continue;
            }
            let ok_name = name.chars().all(|c| c.is_alphanumeric() || " .-_".contains(c) || ('\u{4e00}'..='\u{9fa5}').contains(&c));
            if !ok_name {
                continue;
            }
            if let Some(arr) = list.as_array() {
                let exts: Vec<String> = arr
                    .iter()
                    .filter_map(|x| x.as_str())
                    .map(|x| x.trim_start_matches('.').to_lowercase())
                    .filter(|x| !x.is_empty())
                    .collect();
                if !exts.is_empty() {
                    out.insert(name.clone(), exts);
                }
            }
        }
    }
    out
}

impl QuarkTools {
    pub(super) async fn tool_plan_create(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        let root_fid = optional_string(&a("root_fid"), "root_fid")?.unwrap_or(Self::first_remote_root(env)?);
        let by = optional_string(&a("by"), "by")?.unwrap_or_else(|| "ext".into());
        if !["ext", "category", "modified_month"].contains(&by.as_str()) {
            return Err(AgentToolError::new(AgentError::InvalidArg, "by 只能是 ext / category / modified_month"));
        }
        let target_parent = optional_string(&a("target_parent_fid"), "target_parent_fid")?
            .unwrap_or_else(|| root_fid.clone());
        let include_subdirs = a("include_subdirs").as_bool().unwrap_or(false);
        let default_depth = if include_subdirs { 3 } else { 1 };
        let max_depth = clamp_int(&a("max_depth"), 1, MAX_TREE_DEPTH, default_depth);
        let max_entries = clamp_int(&a("max_entries"), 1, MAX_TREE_ENTRIES as i64, 500) as usize;
        let groups = parse_ext_groups(&a("ext_groups"));
        let group_rules = build_group_rules(&groups);
        env.assert_remote_in_scope(&root_fid).await?;
        env.assert_remote_in_scope(&target_parent).await?;

        // BFS 扫描源目录（只收文件，带 fromFid=所在目录）
        let mut files: Vec<Value> = Vec::new();
        let mut visited: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue: std::collections::VecDeque<(String, i64)> = std::collections::VecDeque::new();
        queue.push_back((root_fid.clone(), 0));
        visited.insert(root_fid.clone());
        let mut truncated = false;
        let max_dir_scan = max_entries;
        let mut scanned_dirs = 0usize;
        let mut incomplete_subtrees = 0usize;
        'outer: while let Some((fid, depth)) = queue.pop_front() {
            if scanned_dirs >= max_dir_scan {
                truncated = true;
                break;
            }
            scanned_dirs += 1;
            let mut page = 1i64;
            loop {
                let res = env.list_dir_page(&fid, page, MAX_PAGE_SIZE, true).await?;
                let list = res.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
                for item in &list {
                    let is_dir = item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false);
                    if is_dir {
                        if include_subdirs && depth + 1 < max_depth {
                            let child = item.get("fid").and_then(|v| v.as_str()).unwrap_or("").to_string();
                            if !child.is_empty() && visited.insert(child.clone()) {
                                queue.push_back((child, depth + 1));
                            }
                        } else if include_subdirs {
                            incomplete_subtrees += 1;
                        }
                    } else {
                        let mut f = item.clone();
                        f["fromFid"] = json!(fid);
                        files.push(f);
                        if files.len() >= max_entries {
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

        // 目标父目录下已有子目录（name→fid；翻页上限 50 页）
        let mut existing_dirs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut parent_incomplete = false;
        let mut page = 1i64;
        loop {
            let res = env.list_dir_page(&target_parent, page, MAX_PAGE_SIZE, true).await?;
            let list = res.get("list").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            for item in &list {
                if item.get("dir").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let f = item.get("fid").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    if !name.is_empty() && !f.is_empty() {
                        existing_dirs.insert(name, f);
                    }
                }
            }
            let has_more = res.get("hasMore").and_then(|v| v.as_bool()).unwrap_or(false);
            if !has_more {
                break;
            }
            if page >= 50 {
                parent_incomplete = true;
                break;
            }
            page += 1;
        }

        // 生成条目
        let mut entries: Vec<Value> = Vec::new();
        let mut new_dirs: Vec<String> = Vec::new();
        let mut planned_targets: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        let mut conflict_check_complete = true;
        for f in &files {
            let group = group_of(f, &by, &group_rules);
            if group.is_empty() {
                entries.push(json!({
                    "fid": f.get("fid").cloned(), "name": f.get("name").cloned(),
                    "fromFid": f.get("fromFid").cloned(), "action": "move",
                    "skip": true, "skipReason": "未匹配到任何分组规则",
                }));
                continue;
            }
            let from_fid = f.get("fromFid").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let to_fid = existing_dirs.get(&group).cloned().unwrap_or_default();
            if !to_fid.is_empty() && from_fid == to_fid {
                entries.push(json!({
                    "fid": f.get("fid").cloned(), "name": f.get("name").cloned(),
                    "fromFid": f.get("fromFid").cloned(), "action": "move",
                    "skip": true, "skipReason": format!("已位于「{group}」中"),
                }));
                continue;
            }
            let name = f.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let mut conflict = false;
            let mut conflict_with: Value = Value::Null;
            let mut item_conflict_incomplete = false;
            if !to_fid.is_empty() {
                let c2 = env.find_name_conflict(&to_fid, name, None).await;
                conflict = c2.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false);
                conflict_with = c2.get("existing_fid").cloned().unwrap_or(Value::Null);
                if !c2.get("fully_scanned").and_then(|v| v.as_bool()).unwrap_or(true) {
                    conflict_check_complete = false;
                    item_conflict_incomplete = true;
                }
            }
            let target_bucket = if !to_fid.is_empty() {
                to_fid.clone()
            } else {
                format!("dir:{target_parent}:{group}")
            };
            if !name.is_empty() && !planned_targets.insert((target_bucket, name.to_string())) {
                conflict = true;
            }
            if to_fid.is_empty() && !new_dirs.contains(&group) {
                new_dirs.push(group.clone());
            }
            entries.push(json!({
                "fid": f.get("fid").cloned(), "name": f.get("name").cloned(),
                "fromFid": f.get("fromFid").cloned(), "action": "move",
                "toFid": to_fid, "toDirName": group,
                "reason": match by.as_str() {
                    "category" => format!("按分类归入「{group}」"),
                    "modified_month" => format!("按修改月份归入「{group}」"),
                    _ => format!("按扩展名归入「{group}」"),
                },
                "conflict": conflict,
                "conflictWith": if conflict { conflict_with } else { Value::Null },
                "conflictCheckIncomplete": item_conflict_incomplete,
            }));
        }

        let rules = json!({
            "by": by,
            "target_parent_fid": target_parent,
            "include_subdirs": include_subdirs,
            "max_depth": max_depth,
            "groups": if by == "ext" { groups.keys().cloned().collect::<Vec<_>>() } else { vec![] },
        });
        let notes = if truncated { format!("扫描达到条目上限 {max_entries}，计划不完整") } else { String::new() };
        let plan = self.plans.create("organize", &root_fid, &rules, &entries, &notes)?;
        const PLAN_PREVIEW_LIMIT: usize = 50;
        let entries_total = entries.len();
        let entries_truncated = entries_total > PLAN_PREVIEW_LIMIT;
        let mut plan_compact = plan.clone();
        if let Some(obj) = plan_compact.as_object_mut() {
            if let Some(arr) = obj.get_mut("entries").and_then(|v| v.as_array_mut()) {
                if arr.len() > PLAN_PREVIEW_LIMIT {
                    arr.truncate(PLAN_PREVIEW_LIMIT);
                }
            }
            obj.insert("entries_total".into(), json!(entries_total));
            obj.insert("entries_truncated".into(), json!(entries_truncated));
        }
        let entry_preview: Vec<Value> = entries
            .iter()
            .take(PLAN_PREVIEW_LIMIT)
            .map(|e| {
                json!({
                    "fid": e.get("fid").cloned().unwrap_or(Value::Null),
                    "name": e.get("name").cloned().unwrap_or(Value::Null),
                    "from_fid": e.get("fromFid").cloned().unwrap_or(Value::Null),
                    "to_dir": e.get("toDirName").cloned().unwrap_or(Value::Null),
                    "to_fid": e.get("toFid").cloned().unwrap_or(Value::Null),
                    "action": e.get("action").cloned().unwrap_or(Value::Null),
                    "conflict": e.get("conflict").cloned().unwrap_or(json!(false)),
                    "skip": e.get("skip").cloned().unwrap_or(json!(false)),
                    "reason": e.get("reason").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        Ok(json!({
            "plan": plan_compact,
            "scan": {
                "root_fid": root_fid,
                "target_parent_fid": target_parent,
                "files_found": files.len(),
                "truncated": truncated,
                "incomplete_subtrees": incomplete_subtrees,
                "target_parent_scan_complete": !parent_incomplete,
                "conflict_check_complete": conflict_check_complete,
                "new_dirs": new_dirs,
            },
            "entries": entry_preview,
            "entries_total": entries_total,
            "entries_truncated": entries_truncated,
            "next_step": "把 plan_id/revision/content_hash 交给用户确认后，再调用 plan_execute 执行；计划内容变化会导致授权失效。",
        }))
    }

    pub(super) async fn tool_plan_execute(&self, env: &ToolEnv, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_writable("执行计划")?;
        let plan_id = require_string(&a("plan_id"), "plan_id", true)?;
        let revision_raw = a("revision");
        let revision = revision_raw.as_u64();
        let content_hash = optional_string(&a("content_hash"), "content_hash")?;
        let plan = self
            .plans
            .claim_executable(&plan_id, revision, content_hash.as_deref())?;
        struct PlanGuard {
            plans: StdArc<PlanStore>,
            plan_id: String,
            completed: bool,
        }
        impl Drop for PlanGuard {
            fn drop(&mut self) {
                if !self.completed {
                    self.plans.abort_executing(&self.plan_id);
                }
            }
        }
        let mut plan_guard = PlanGuard {
            plans: self.plans.clone(),
            plan_id: plan_id.clone(),
            completed: false,
        };
        let stop_on_error = a("stop_on_error").as_bool().unwrap_or(false);
        let allow_conflict = a("allow_conflict").as_bool().unwrap_or(false);
        let new_dir_parent = plan
            .rules
            .get("target_parent_fid")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&plan.root_fid)
            .to_string();
        let mut new_dir_parent_verified = false;
        let mut created_dirs: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        let mut moved_targets: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        let mut results: Vec<Value> = Vec::new();
        let mut counters = json!({"success":0,"accepted":0,"failed":0,"skipped":0,"unknown":0,"total": plan.entries.len()});
        let mut stopped = false;

        for entry in &plan.entries {
            if stopped {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "因前面的失败而停止"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                continue;
            }
            if entry.skip {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": if entry.skip_reason.is_empty() { "规则判定跳过".to_string() } else { entry.skip_reason.clone() }}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                continue;
            }
            if entry.conflict && !allow_conflict {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "目标目录存在同名冲突，默认跳过"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                continue;
            }
            if env.scope.remote_roots.iter().any(|r| r == &entry.fid) {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "不能直接移动授权根目录本身"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            // 执行前重新核对当前归属（不是计划生成时的 fromFid：条目可能已被移出或改位置）
            let info = match env.safe_info(&entry.fid).await {
                Ok(v) => v,
                Err(e) => {
                    results.push(json!({"index": entry.index, "fid": entry.fid, "status": "unknown", "reason": format!("无法确认条目当前位置：{}", e.message)}));
                    counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                    if stop_on_error {
                        stopped = true;
                    }
                    continue;
                }
            };
            if info.get("_approximate").and_then(Value::as_bool) == Some(true) {
                results.push(json!({
                    "index": entry.index,
                    "fid": entry.fid,
                    "status": "unknown",
                    "reason": "无法从服务端实时确认条目位置（仅命中本地近似缓存），已跳过执行",
                }));
                counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            let current_parent = info
                .get("pdirFid")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or(ROOT_FID)
                .to_string();
            if env.assert_remote_in_scope(&current_parent).await.is_err() {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "条目已不在授权范围内"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            // A01：检测条目是否在计划生成后被移动至其他目录
            if !entry.from_fid.is_empty() && current_parent != entry.from_fid {
                results.push(json!({
                    "index": entry.index,
                    "fid": entry.fid,
                    "status": "unknown",
                    "reason": format!("文件位置已变化（计划中父目录为 {}，当前为 {}）", entry.from_fid, current_parent),
                }));
                counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            let current_name = info.get("name").and_then(|v| v.as_str()).unwrap_or("");
            if current_name != entry.name {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "unknown", "reason": format!("文件名称已变化（计划中为 {}，当前为 {}）", entry.name, current_name)}));
                counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            // 目标 fid：entry.toFid → createdDirs → 定位/创建目录
            let mut to_fid = entry.to_fid.clone();
            if to_fid.is_empty() && !entry.to_dir_name.is_empty() {
                if let Some(f) = created_dirs.get(&entry.to_dir_name) {
                    to_fid = f.clone();
                } else if let Some(found) = env.locate_child_dir(&new_dir_parent, &entry.to_dir_name, 3).await {
                    if let Some(f) = found.get("fid").and_then(|v| v.as_str()) {
                        to_fid = f.to_string();
                        created_dirs.insert(entry.to_dir_name.clone(), to_fid.clone());
                    }
                } else {
                    if !new_dir_parent_verified {
                        if let Err(e) = env.assert_remote_in_scope(&new_dir_parent).await {
                            results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": format!("目标父目录不在授权范围内：{}", e.message)}));
                            counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                            if stop_on_error {
                                stopped = true;
                            }
                            continue;
                        }
                        new_dir_parent_verified = true;
                    }
                    let accepted = env.deps.core_call(env.generation,
                        "fs.mkdir",
                        &json!({ "pdirFid": new_dir_parent, "name": entry.to_dir_name }),
                    ).await;
                    if let Err(e) = accepted {
                        results.push(json!({"index": entry.index, "fid": entry.fid, "status": "failed", "reason": format!("创建目录失败：{}", e.message)}));
                        counters["failed"] = json!(counters["failed"].as_i64().unwrap_or(0) + 1);
                        if stop_on_error {
                            stopped = true;
                        }
                        continue;
                    }
                    match env.locate_child_dir(&new_dir_parent, &entry.to_dir_name, 6).await {
                        Some(found) => {
                            if let Some(f) = found.get("fid").and_then(|v| v.as_str()) {
                                to_fid = f.to_string();
                                created_dirs.insert(entry.to_dir_name.clone(), to_fid.clone());
                            }
                        }
                        None => {
                            results.push(json!({
                                "index": entry.index, "fid": entry.fid, "status": "unknown",
                                "reason": format!("创建目录「{}」后未能确认其 fid；服务端列表可能仍有延迟，请稍后重新生成计划再执行", entry.to_dir_name),
                            }));
                            counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                            if stop_on_error {
                                stopped = true;
                            }
                            continue;
                        }
                    }
                }
            }
            if to_fid.is_empty() {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "failed", "reason": "无法确定目标目录 fid"}));
                counters["failed"] = json!(counters["failed"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            if env.assert_remote_in_scope(&to_fid).await.is_err() {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "目标目录不在授权范围内"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                if stop_on_error {
                    stopped = true;
                }
                continue;
            }
            if current_parent == to_fid {
                results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "条目已位于目标目录，无需移动"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                continue;
            }
            if !allow_conflict {
                if moved_targets.contains(&(to_fid.clone(), entry.name.clone())) {
                    results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "本批计划已向目标目录移入同名文件，默认跳过"}));
                    counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                    if stop_on_error {
                        stopped = true;
                    }
                    continue;
                }
                let live_c = env.find_name_conflict(&to_fid, &entry.name, Some(&entry.fid)).await;
                if live_c.get("conflict").and_then(|v| v.as_bool()).unwrap_or(false) {
                    results.push(json!({"index": entry.index, "fid": entry.fid, "status": "skipped", "reason": "目标目录已存在同名冲突，默认跳过"}));
                    counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
                    if stop_on_error {
                        stopped = true;
                    }
                    continue;
                }
                if !live_c.get("fully_scanned").and_then(|v| v.as_bool()).unwrap_or(true) {
                    results.push(json!({"index": entry.index, "fid": entry.fid, "status": "unknown", "reason": "目标目录同名冲突预检未完成，默认跳过"}));
                    counters["unknown"] = json!(counters["unknown"].as_i64().unwrap_or(0) + 1);
                    if stop_on_error {
                        stopped = true;
                    }
                    continue;
                }
            }
            match env
                .deps
                .core_call(env.generation, "fs.move", &json!({"fids":[entry.fid.clone()], "toFid": to_fid})).await
            {
                Ok(accepted) => {
                    moved_targets.insert((to_fid.clone(), entry.name.clone()));
                    env.invalidate_list_cache(&to_fid);
                    if !current_parent.is_empty() {
                        env.invalidate_list_cache(&current_parent);
                    }
                    results.push(json!({
                        "index": entry.index, "fid": entry.fid, "status": "accepted",
                        "to_fid": to_fid,
                        "task_id": accepted.get("taskId").cloned().unwrap_or(Value::Null),
                        "note": "服务端已受理；如需确认请用 file_info 核对新的父目录。",
                    }));
                    counters["accepted"] = json!(counters["accepted"].as_i64().unwrap_or(0) + 1);
                }
                Err(e) => {
                    let (status, bucket) = match e.code {
                        AgentError::OutOfScope => ("skipped", "skipped"),
                        _ => ("failed", "failed"),
                    };
                    let code_out = e
                        .raw_code
                        .clone()
                        .unwrap_or_else(|| e.code.as_str().to_string());
                    results.push(json!({"index": entry.index, "fid": entry.fid, "status": status, "reason": e.message, "code": code_out}));
                    counters[bucket] = json!(counters[bucket].as_i64().unwrap_or(0) + 1);
                    if stop_on_error {
                        stopped = true;
                    }
                }
            }
        }

        // 循环外异常兜底在 Rust 中由 per-entry Result 处理；此处保证 summary 与 results 行数一致。
        let processed = results.len();
        if processed < plan.entries.len() {
            for i in processed..plan.entries.len() {
                results.push(json!({"index": i, "fid": "", "status": "skipped", "reason": "执行因异常中断，该条目未被处理"}));
                counters["skipped"] = json!(counters["skipped"].as_i64().unwrap_or(0) + 1);
            }
        }
        let partial = counters["failed"].as_i64().unwrap_or(0) > 0 || counters["unknown"].as_i64().unwrap_or(0) > 0;
        let snapshot = self.plans.mark_executed(&plan_id, &json!(results), &counters)?;
        plan_guard.completed = true;
        Ok(json!({
            "plan_id": plan_id,
            "revision": plan.revision,
            "content_hash": plan.hash,
            "summary": counters,
            "results": results,
            "partial": partial,
            "note": if partial {
                "请按 index 逐条核对，不要整体重试（已受理的条目不需要重新提交）。"
            } else {
                "全部条目已被服务端受理或跳过。"
            },
            "plan": snapshot,
        }))
    }

    pub(super) async fn tool_delete_entries(&self, env: &ToolEnv, _args: &Value, a: &(dyn Fn(&str) -> Value + Sync)) -> Result<Value, AgentToolError> {
        env.assert_deletable()?;
        let fids: Vec<String> = a("fids")
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.trim().to_string())).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        if fids.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "fids 不能为空"));
        }
        if fids.len() > 50 {
            return Err(AgentToolError::new(AgentError::Limit, "单次最多删除 50 个条目"));
        }
        for fid in &fids {
            env.assert_remote_strict_descendant(fid, "删除").await?;
        }
        // 当前真实状态（名称用于确认；fail-closed）
        let mut current: Vec<(String, String, bool)> = Vec::new();
        for fid in &fids {
            let info = env.safe_info(fid).await?;
            current.push((
                fid.clone(),
                info.get("name").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                info.get("dir").and_then(|v| v.as_bool()).unwrap_or(false),
            ));
        }
        let dry_run = a("dry_run").as_bool().unwrap_or(true);
        let planned: Vec<Value> = current
            .iter()
            .map(|(fid, name, dir)| json!({"fid": fid, "name": name, "dir": dir}))
            .collect();
        if dry_run {
            return Ok(json!({
                "dry_run": true,
                "entries": planned,
                "note": "确认目标后请传 dry_run:false 并让 confirm_names 与本列表名称逐一对应；删除会进入网盘回收站（可恢复）。",
            }));
        }
        // 目标确认：confirm_names 必须与当前名称集合完全一致（防止 fid 混淆/过期）
        let confirm: Vec<String> = a("confirm_names")
            .as_array()
            .map(|arr| arr.iter().filter_map(|v| v.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let mut expect: Vec<String> = current.iter().map(|(_, n, _)| n.clone()).collect();
        let mut given = confirm.clone();
        expect.sort();
        given.sort();
        if expect != given {
            return Err(AgentToolError::new(
                AgentError::Conflict,
                "confirm_names 与当前目标不一致，未执行删除",
            )
            .with_hint("请先 dry_run 获取最新名称，再把名称逐一确认后重试"));
        }
        let accepted = env.deps.core_call(env.generation, "fs.remove", &json!({ "fids": fids })).await?;
        let task_id = accepted.get("taskId").cloned();
        // 核对对象本身即可确认删除。不要先等待可能长期未知的服务端任务状态，
        // 否则已完成删除也会无意义地阻塞一分钟；task_id 仍保留供排查。
        // 逐项核对是否真的已不可见（NOT_FOUND=已删除；超时仍可见=不确定）。
        // 删除是写操作：核对必须新鲜读取（清掉本次调用内的旧缓存）。
        // 批量轮询：每轮同时查所有未确认 fid，最多 15 轮 × 2s（最坏 30s）——
        // 50 个 fid 若逐个串行最坏 25 分钟，会超出 MCP 适配器 15 分钟超时。
        env.info_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        env.list_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        let mut pending: Vec<(String, String)> =
            current.iter().map(|(f, n, _)| (f.clone(), n.clone())).collect();
        let mut results: Vec<Value> = Vec::new();
        for _round in 0..15u32 {
            let mut next: Vec<(String, String)> = Vec::new();
            for (fid, name) in &pending {
                // 每次查询都绕过 info 缓存与 recent 兜底（删除后的 NOT_FOUND 不能被重试吞掉）
                match env
                    .deps
                    .core_call(env.generation, "fs.info", &json!({ "fid": fid }))
                    .await
                {
                    Err(e) if is_not_found(&e) => {
                        results.push(json!({"fid": fid, "name": name, "status": "deleted"}));
                    }
                    Err(e) if is_session_abort(&e) => {
                        return Err(e);
                    }
                    Err(_) => {
                        // 网络等其他错误：如实 uncertain，不再重试该项
                        results.push(json!({"fid": fid, "name": name, "status": "uncertain"}));
                    }
                    Ok(_) => next.push((fid.clone(), name.clone())),
                }
            }
            pending = next;
            if pending.is_empty() {
                break;
            }
            if _round + 1 < 15 {
                tokio::time::sleep(Duration::from_millis(2000)).await;
            }
        }
        for (fid, name) in &pending {
            results.push(json!({"fid": fid, "name": name, "status": "uncertain"}));
        }
        let all_confirmed=results.iter().all(|r|r["status"]=="deleted");
        Ok(json!({
            "deleted_to_recycle": all_confirmed,
            "accepted": true,
            "task_id": task_id,
            "results": results,
            "note": if all_confirmed {"全部目标已确认删除至回收站（可恢复）。"} else {"删除请求已受理；仅 status=deleted 的目标已确认删除。status=uncertain 的目标请稍后用 list_dir 复核，不能认定已删除。"},
        }))
    }
}

// ---------------------------------------------------------------------------
// 文本读取（严格 UTF-8、NUL 检测、截断边界回退、BOM 去除、哈希）
// ---------------------------------------------------------------------------

/// 判断错误是否为"对象不存在"（仅上游 NOT_FOUND / 本地 NotFound；绝不把 400 INVALID_ARG 当作已删除）。
pub(super) fn is_not_found(e: &AgentToolError) -> bool {
    e.code == AgentError::NotFound
        || e.raw_code.as_deref() == Some("NOT_FOUND")
        || e.upstream_code
            .as_ref()
            .and_then(|v| v.as_str())
            .map(|c| c == "NOT_FOUND")
            .unwrap_or(false)
}

pub(super) fn file_hex_digest(path: &std::path::Path, kind: &str) -> Option<String> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).ok()?;
    let mut buf = [0u8; 65536];
    match kind {
        "sha256" => {
            use sha2::Digest;
            let mut h = sha2::Sha256::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
            Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
        }
        "sha1" => {
            use sha1::Digest;
            let mut h = sha1::Sha1::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
            Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
        }
        "md5" => {
            use md5::Digest;
            let mut h = md5::Md5::new();
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => h.update(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                }
            }
            Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
        }
        _ => None,
    }
}

/// 在阻塞线程池执行缓存下载一致性校验，避免 `file_hex_digest` 阻塞 Tokio 工作线程。
pub(super) async fn is_cached_download_fresh_async(
    real: std::path::PathBuf,
    info: Value,
    task: Value,
) -> (bool, bool) {
    tokio::task::spawn_blocking(move || is_cached_download_fresh(&real, &info, &task))
        .await
        .unwrap_or((false, false))
}

/// 校验已缓存下载文件是否仍与云端当前版本一致且未被本地修改（A09）。
/// 返回 `(usable, digest_verified)`。
pub(super) fn is_cached_download_fresh(real: &std::path::Path, info: &Value, task: &Value) -> (bool, bool) {
    let Ok(meta) = std::fs::metadata(real) else {
        return (false, false);
    };
    if !meta.is_file() {
        return (false, false);
    }
    if let Some(expected_size) = info.get("size").and_then(|v| v.as_u64()) {
        if meta.len() != expected_size {
            return (false, false);
        }
    }
    let mut digest_verified = false;
    for (field, kind, hex_len) in [("sha256", "sha256", 64), ("sha1", "sha1", 40), ("md5", "md5", 32)] {
        if let Some(raw) = info.get(field).and_then(|v| v.as_str()) {
            let want = raw.trim().to_ascii_lowercase();
            if want.len() == hex_len && want.bytes().all(|b| b.is_ascii_hexdigit()) {
                match file_hex_digest(real, kind) {
                    Some(actual) if actual == want => {
                        digest_verified = true;
                        break;
                    }
                    _ => return (false, false),
                }
            }
        }
    }
    let task_done_ms = task
        .get("updatedAt")
        .or_else(|| task.get("updated_at"))
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    if task_done_ms > 0 {
        let remote_updated_ms = info.get("updatedAt").and_then(|v| v.as_u64()).unwrap_or(0);
        if remote_updated_ms > task_done_ms {
            return (false, false);
        }
        let local_mtime_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        if local_mtime_ms > task_done_ms.saturating_add(1_000) {
            return (false, false);
        }
    }
    (true, digest_verified)
}

/// 分片读取文本文件（A14）：支持 `offset`（按字节 seek 并自动跳过起始孤立 UTF-8 续字节）。
pub fn read_text_at_offset(
    path: &std::path::Path,
    offset: u64,
    max_bytes: usize,
) -> Result<Value, AgentToolError> {
    let meta = std::fs::metadata(path).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            AgentToolError::new(AgentError::NotFound, format!("本地文件不存在：{}", path.display()))
        } else {
            AgentToolError::new(AgentError::Internal, format!("无法读取文件元数据：{e}"))
        }
    })?;
    if !meta.is_file() {
        return Err(AgentToolError::new(AgentError::InvalidArg, "只能读取普通文件"));
    }
    let total = meta.len();
    if offset >= total {
        let empty_hash = crate::policy::sha256_hex_bytes(&[]);
        return Ok(json!({
            "path": path.to_string_lossy(),
            "name": path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
            "text": "",
            "bytes": 0,
            "total_bytes": total,
            "offset": total,
            "next_offset": total,
            "has_more": false,
            "truncated": offset > 0 && total > 0,
            "encoding": "utf-8",
            "sha256": empty_hash,
            "sha256_of": if total == 0 { "whole_file" } else { "read_slice" },
        }));
    }
    let remaining = (total - offset) as usize;
    let want = remaining.min(max_bytes);
    use std::io::{Read, Seek, SeekFrom};
    let mut buf = vec![0u8; want];
    let mut used = 0usize;
    {
        let mut f = std::fs::File::open(path)
            .map_err(|e| AgentToolError::new(AgentError::Internal, format!("无法打开文件：{e}")))?;
        if offset > 0 {
            f.seek(SeekFrom::Start(offset))
                .map_err(|e| AgentToolError::new(AgentError::Internal, format!("定位文件偏移失败：{e}")))?;
        }
        while used < want {
            match f.read(&mut buf[used..]) {
                Ok(0) => break,
                Ok(n) => used += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(AgentToolError::new(AgentError::Internal, format!("读取文件失败：{e}"))),
            }
        }
    }
    buf.truncate(used);
    if buf.contains(&0) {
        return Err(AgentToolError::new(AgentError::Limit, "文件看起来是二进制（包含 NUL 字节），不能用文本工具读取"));
    }
    let mut lead_skip = 0usize;
    if offset > 0 {
        while lead_skip < buf.len() && lead_skip < 3 && (buf[lead_skip] & 0xC0) == 0x80 {
            lead_skip += 1;
        }
    }
    let slice = &buf[lead_skip..];
    let hit_tail = offset.saturating_add(used as u64) < total;
    let mut end_rel = slice.len();
    let mut text = match std::str::from_utf8(&slice[..end_rel]) {
        Ok(t) => t.to_string(),
        Err(e) => {
            if hit_tail && e.valid_up_to() > 0 && end_rel.saturating_sub(e.valid_up_to()) <= 3 {
                end_rel = e.valid_up_to();
                std::str::from_utf8(&slice[..end_rel])
                    .map_err(|_| AgentToolError::new(AgentError::Limit, "文件不是有效的 UTF-8 文本"))?
                    .to_string()
            } else {
                return Err(AgentToolError::new(AgentError::Limit, "文件不是有效的 UTF-8 文本"));
            }
        }
    };
    let actual_start = offset.saturating_add(lead_skip as u64);
    let actual_end = actual_start.saturating_add(end_rel as u64);
    if actual_start == 0 && text.starts_with('\u{feff}') {
        text = text.trim_start_matches('\u{feff}').to_string();
    }
    let valid_slice = &slice[..end_rel];
    let hash = crate::policy::sha256_hex_bytes(valid_slice);
    let has_more = actual_end < total;
    Ok(json!({
        "path": path.to_string_lossy(),
        "name": path.file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_default(),
        "text": text,
        "bytes": valid_slice.len(),
        "total_bytes": total,
        "offset": actual_start,
        "next_offset": actual_end,
        "has_more": has_more,
        "truncated": actual_start > 0 || has_more,
        "encoding": "utf-8",
        "sha256": hash,
        "sha256_of": if actual_start == 0 && !has_more {
            "whole_file"
        } else if actual_start == 0 {
            "read_prefix"
        } else {
            "read_slice"
        },
    }))
}

/// 读取文本文件（从 offset=0 开始，保留兼容签名）。
pub fn read_text_at(path: &std::path::Path, max_bytes: usize) -> Result<Value, AgentToolError> {
    read_text_at_offset(path, 0, max_bytes)
}

