//! Optional, read-only drive tools. Only allowlisted fields cross the IPC boundary.
use crate::{
    features::Feature,
    files::{
        accepted_checked, file_item, merge_accepted_batches, number, page_metrics, text, truth,
        BATCH_CHUNK_SIZE,
    },
    Core, Error, Result,
};
use reqwest::{Method, Url};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::HashSet;

fn invalid() -> Error {
    Error::new("INVALID_ARG", "工具参数无效")
}
fn arg<'a>(p: &'a Value, k: &str, n: usize) -> Result<&'a str> {
    p[k].as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= n && !s.contains('\0'))
        .ok_or_else(invalid)
}
fn feature(action: &str) -> Result<Feature> {
    Ok(match action {
        "pins" | "pin" | "unpin" | "common" | "star" | "unstar" | "starred" => Feature::Favorites,
        "layout" | "setLayout" | "clearLayout" => Feature::Layout,
        "progress" | "saveProgress" | "clearProgress" => Feature::Resume,
        "shares" | "shareCreate" | "shareDelete" | "shareUpdates" => Feature::Shares,
        "recent" => Feature::Recent,
        "created" | "saved" => Feature::Saved,
        "expiry" => Feature::Expiry,
        "content" => Feature::Content,
        "scan" | "digest" => Feature::Duplicates,
        "deepRecycle" | "deepRecycleRecover" | "deepRecycleRemove" => Feature::DeepRecycle,
        "series" => Feature::SeriesView,
        "devices" => Feature::DeviceBackup,
        "docConvert" | "docConvertTask" => Feature::DocConvert,
        _ => return Err(invalid()),
    })
}
fn share_item(v: &Value) -> Value {
    let url = v["share_url"]
        .as_str()
        .and_then(|s| Url::parse(s).ok())
        .filter(|u| {
            u.scheme() == "https"
                && u.host_str() == Some("pan.quark.cn")
                && u.username().is_empty()
                && u.password().is_none()
                && u.port().is_none()
                && u.path().strip_prefix("/s/").is_some_and(|k| {
                    !k.is_empty()
                        && k.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
                })
        })
        .map(|u| format!("https://pan.quark.cn{}", u.path()));
    json!({
        "shareId": text(&v["share_id"]),
        "pwdId": text(&v["pwd_id"]),
        "name": text(&v["title"]),
        "url": url,
        "passcode": text(&v["passcode"]),
        "urlType": number(&v["url_type"], 1),
        "fileNum": number(&v["file_num"], 0),
        "createdAt": number(&v["created_at"], 0),
        "expires": number(&v["expired_at"], 0),
        "status": number(&v["status"], -1),
        "visits": number(&v["visit_user_count"], 0),
        "updateCount": number(&v["update_file_cnt"], 0),
    })
}
fn normalize(action: &str, env: &Value, page: i64, size: i64) -> Result<Value> {
    let data = &env["data"];
    if action == "expiry" {
        let total = number(&data["total"], -1);
        if total < 0 {
            return Err(Error::new("SERVER", "未能确认即将过期的项目数"));
        }
        return Ok(json!({"total":total}));
    }
    let raw = data
        .as_array()
        .or_else(|| data["list"].as_array())
        .ok_or_else(|| Error::new("SERVER", "云端未返回可用列表"))?;
    let total = number(&env["metadata"]["_total"], -1);
    let (effective_size, mut more) = page_metrics(env, page, size, raw.len(), total);
    let mut rows = vec![];
    let mut seen = HashSet::new();
    let mut cursor = Value::Null;
    if action == "recent" {
        let c = &data["next_query_cursor"];
        more = !truth(&data["last_page"])
            && !truth(&c["last_page"])
            && !raw.is_empty()
            && c.is_object();
        if more {
            cursor = json!({"max_tm":c["max_tm"],"log_page":c["log_page"],"group_ids":c["group_ids"],"last_page":false});
        }
    }
    if action == "created" {
        more = false;
    }
    for group in raw {
        if matches!(action, "shares" | "shareUpdates") {
            rows.push(share_item(group));
            continue;
        }
        let files = group["files"]
            .as_array()
            .or_else(|| group["file_list"].as_array());
        let list = if !group["fid"].is_null() {
            std::slice::from_ref(group)
        } else {
            files
                .map(Vec::as_slice)
                .unwrap_or_else(|| std::slice::from_ref(group))
        };
        for v in list {
            let f = if v["file_info"].is_object() {
                &v["file_info"]
            } else {
                v
            };
            let mut row = file_item(f);
            let id = text(&row["fid"]);
            if id.is_empty() || !seen.insert(id) {
                continue;
            }
            if action == "common" {
                row["dir"] = json!(true);
            }
            if action == "recent" {
                row["eventAt"] = json!(number(&f["event_extra"]["event_tm"], 0));
            }
            rows.push(row);
        }
    }
    if !raw.is_empty() && rows.is_empty() {
        return Err(Error::new("SERVER", "此版本暂不支持云端返回的记录格式"));
    }
    Ok(json!({"list":rows,"hasMore":more,"total":total,"size":effective_size,"cursor":cursor}))
}

fn collect_unique_ids(arr: Option<&Vec<Value>>, max_len: usize) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let out: Vec<String> = arr
        .into_iter()
        .flatten()
        .filter_map(|v| {
            v.as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= max_len && !s.contains('\0'))
                .map(str::to_owned)
        })
        .filter(|id| seen.insert(id.clone()))
        .collect();
    if out.is_empty() {
        Err(invalid())
    } else {
        Ok(out)
    }
}

impl Core {
    pub(crate) async fn library(&self, p: Value) -> Result<Value> {
        let gen = self.request_generation(&p)?;
        let action = arg(&p, "action", 32)?;
        let f = feature(action)?;
        self.run_feature(f,async{
            let binding=self.account_key().ok_or_else(||Error::new("NEED_LOGIN","请先登录夸克网盘"))?;
            self.ensure_session(gen)?;
            let page=number(&p["page"],1).clamp(1,10000);
            let size=40;
            let out=match action {
                "pins"|"pin"|"unpin"|"layout"|"setLayout"|"clearLayout"|"progress"|"saveProgress"|"clearProgress"=>{
                    return self.local_library(gen,&binding,f,action,&p);
                }
                "common"=>self.post_in_session(gen,"/1/clouddrive/folder/list",json!({"type":"drive_common","page":page,"size":size,"fetch_total":0,"sort":"updated_at:desc","fetch_pdir_name":0})).await?,
                "shares"=>self.get_in_session(gen,"/1/clouddrive/share/mypage/detail",&[
                    ("_page",page.to_string()),("_size",size.to_string()),("_order_field","created_at".into()),("_order_type","desc".into()),("_fetch_total","1".into()),("_fetch_notify_follow","1".into()),("_share_type","0,1".into()),("_filter","all".into())]).await?,
                "recent"=>{
                    let mut body=json!({"item_size":size,"fetch_content_tag":1,"read_changelog":0,"fetch_pdir_name":1,"scene":"home_sub_page","file_source":"ex_offline_video","ex_source":"SAVE_SHARE","merge_batch_name":"SERIES","merge_global_group_name":"SERIES_PLAY"});
                    if p["video"]==true{body["q_cat"]=json!("video");}
                    if let Some(c)=p["cursor"].as_object(){
                        if p["cursor"].to_string().len()>8192 || !c.keys().all(|k|matches!(k.as_str(),"max_tm"|"log_page"|"group_ids"|"last_page")){return Err(invalid());}
                        body["query_cursor"]=p["cursor"].clone();
                    }
                    self.request(gen,Method::POST,"/1/clouddrive/behavior/recent/list",&[("kkkk","1".into())],Some(body)).await?
                }
                "created"=>self.post_in_session(gen,"/1/clouddrive/file/list_recent_create_file",json!({"scene":"file_list"})).await?,
                "saved"=>self.request(gen,Method::POST,"/1/clouddrive/share/v2/saveas/list",&[("kkkk","1".into())],Some(json!({"page":page,"size":size,"label":"SAVE_AS_TOP_LAYER","source":"save_as,group_saveas","sort":"updated_at:desc","fetch_all_file":1,"fetch_risk_file_name":1,"last_view_file_size":1,"fetch_dir_file_num":"n"}))).await?,
                "expiry"=>self.get_in_session(gen,"/1/clouddrive/file/recycle/about_expire_info",&[]).await?,
                "content"=>self.get_in_session(gen,"/1/clouddrive/file/content_search",&[("q",arg(&p,"keyword",512)?.into()),("_page",page.to_string()),("_size",size.to_string()),("_fetch_total","1".into())]).await?,
                "scan"=>return self.file_page(gen,&json!({"pdirFid":arg(&p,"fid",256)?,"page":page,"size":200,"sort":"file_type:asc,size:desc"}),false).await,
                "digest"=>return self.small_digest(gen,arg(&p,"fid",256)?).await,
                "star" | "unstar" => {
                    let fids = collect_unique_ids(p["fids"].as_array(), 256)?;
                    let path = if action == "star" {
                        "/1/clouddrive/file/label/add"
                    } else {
                        "/1/clouddrive/file/label/del"
                    };
                    let mut succeeded_fids: Vec<String> = Vec::new();
                    let chunks: Vec<&[String]> = fids.chunks(BATCH_CHUNK_SIZE).collect();
                    for (idx, chunk) in chunks.iter().enumerate() {
                        self.ensure_session(gen)?;
                        match self
                            .post_in_session(gen, path, json!({"fids": chunk, "label": "LIKE"}))
                            .await
                        {
                            Ok(_) => succeeded_fids.extend(chunk.iter().cloned()),
                            Err(e) => {
                                if succeeded_fids.is_empty() {
                                    return Err(e);
                                }
                                let unprocessed_fids: Vec<String> = chunks[idx + 1..]
                                    .iter()
                                    .flat_map(|c| c.iter().cloned())
                                    .collect();
                                return Ok(json!({
                                    "ok": false,
                                    "partial": true,
                                    "starred": action == "star",
                                    "count": succeeded_fids.len(),
                                    "succeededFids": succeeded_fids,
                                    "failedFids": chunk,
                                    "unprocessedFids": unprocessed_fids,
                                    "error": {"code": e.code, "message": e.message},
                                }));
                            }
                        }
                    }
                    return Ok(json!({
                        "ok": true,
                        "starred": action == "star",
                        "count": succeeded_fids.len(),
                        "succeededFids": succeeded_fids,
                        "failedFids": [],
                        "unprocessedFids": [],
                    }));
                }
                "starred" => {
                    self.request(gen, Method::POST, "/2/clouddrive/file/advanced_sort", &[("kkkk", "1".into())],
                        Some(json!({"page": page, "size": size, "label": "LIKE", "fetch_pdir_name": 1, "fetch_like": 1, "fetch_recent_behavior": 1}))).await?
                }
                "shareCreate" => {
                    let fids = collect_unique_ids(p["fids"].as_array(), 256)?;
                    if fids.len() > BATCH_CHUNK_SIZE {
                        return Err(Error::new(
                            "INVALID_ARG",
                            format!(
                                "单条分享最多支持 {} 个项目，当前选择了 {} 个，请分批创建分享",
                                BATCH_CHUNK_SIZE,
                                fids.len()
                            ),
                        ));
                    }
                    let title = p["title"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("分享文件")
                        .chars().take(128).collect::<String>();
                    let passcode = p["passcode"].as_str().map(str::trim).unwrap_or("");
                    if !passcode.is_empty() && (passcode.len() != 4 || !passcode.bytes().all(|b| b.is_ascii_alphanumeric())) {
                        return Err(Error::new("INVALID_ARG", "提取码需为 4 位字母或数字"));
                    }
                    let url_type = if passcode.is_empty() && p["needPasscode"] != true { 1 } else { 2 };
                    let expired_type = match number(&p["expiredType"], 1) {
                        v @ (1..=4) => v,
                        _ => 1,
                    };
                    let mut body = json!({
                        "fid_list": fids,
                        "title": title,
                        "url_type": url_type,
                        "expired_type": expired_type,
                        "support_error_code": ["41060"],
                    });
                    if !passcode.is_empty() {
                        body["passcode"] = json!(passcode);
                    }
                    let env = self.post_in_session(gen, "/1/clouddrive/share", body).await?;
                    let mut share_id = text(&env["data"]["share_id"]);
                    let task_id = text(&env["data"]["task_id"]);
                    if share_id.is_empty() && !task_id.is_empty() {
                        for retry in 0..20 {
                            let task = self.get_in_session(gen, "/1/clouddrive/task", &[("task_id", task_id.clone()), ("retry_index", retry.to_string())]).await?;
                            let td = &task["data"];
                            let sid = text(&td["share_id"]);
                            if !sid.is_empty() {
                                share_id = sid;
                                break;
                            }
                            let st = number(&td["status"], 0);
                            if st == 3 {
                                return Err(Error::new("SERVER", "云端创建分享任务失败"));
                            }
                            if st == 2 {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                        }
                    }
                    if share_id.is_empty() {
                        return Err(Error::new("SERVER", "创建分享超时，请稍后在「我的分享」中查看"));
                    }
                    let pw = self.post_in_session(gen, "/1/clouddrive/share/password", json!({"share_id": share_id})).await?;
                    let mut item = share_item(&pw["data"]);
                    item["shareId"] = json!(share_id);
                    return Ok(json!({"ok": true, "share": item}));
                }
                "shareDelete" => {
                    let ids = collect_unique_ids(p["shareIds"].as_array(), 128)?;
                    const SHARE_DELETE_CHUNK_SIZE: usize = 200;
                    let mut succeeded_ids: Vec<String> = Vec::new();
                    let chunks: Vec<&[String]> = ids.chunks(SHARE_DELETE_CHUNK_SIZE).collect();
                    for (idx, chunk) in chunks.iter().enumerate() {
                        self.ensure_session(gen)?;
                        match self
                            .post_in_session(gen, "/1/clouddrive/share/delete", json!({"share_ids": chunk}))
                            .await
                        {
                            Ok(_) => succeeded_ids.extend(chunk.iter().cloned()),
                            Err(e) => {
                                if succeeded_ids.is_empty() {
                                    return Err(e);
                                }
                                let unprocessed_ids: Vec<String> = chunks[idx + 1..]
                                    .iter()
                                    .flat_map(|c| c.iter().cloned())
                                    .collect();
                                return Ok(json!({
                                    "ok": false,
                                    "partial": true,
                                    "deleted": succeeded_ids.len(),
                                    "succeededIds": succeeded_ids,
                                    "failedIds": chunk,
                                    "unprocessedIds": unprocessed_ids,
                                    "error": {"code": e.code, "message": e.message},
                                }));
                            }
                        }
                    }
                    return Ok(json!({
                        "ok": true,
                        "deleted": succeeded_ids.len(),
                        "succeededIds": succeeded_ids,
                        "failedIds": [],
                        "unprocessedIds": [],
                    }));
                }
                "shareUpdates" => {
                    self.post_in_session(gen, "/1/clouddrive/share/update_list", json!({
                        "page_size": size,
                        "page": page,
                        "fetch_max_file_update_pos": 1,
                        "fetch_total": 1,
                        "fetch_update_files": 1,
                        "share_read_statues": [0, 1],
                        "filter_low_quality_file": 1,
                        "filter_old_share": 1,
                        "filter_share_when_empty_file": 1,
                        "read_update_list": 1
                    })).await?
                }
                "deepRecycle" => {
                    let list_q = [
                        ("_page", page.to_string()),
                        ("_size", size.to_string()),
                        ("_fetch_total", "1".into()),
                        ("fetch_pdir_file_name", "1".into()),
                        ("_sort", "move_deep_recycle_at:desc".into()),
                    ];
                    let cfg_q = [("_fetch_module", "recycle".into())];
                    let (list_env, cfg_res) = tokio::join!(
                        self.get_in_session(gen, "/1/clouddrive/file/deep_recycle/list", &list_q),
                        self.get_in_session(gen, "/1/clouddrive/customize_setting", &cfg_q),
                    );
                    let env = list_env?;
                    if let Err(e) = &cfg_res {
                        if matches!(e.code.as_str(), "NEED_LOGIN" | "ABORTED") {
                            return Err(e.clone());
                        }
                    }
                    let data = &env["data"];
                    let raw = data["list"]
                        .as_array()
                        .ok_or_else(|| Error::new("SERVER", "深度回收站响应缺少列表，请刷新重试"))?;
                    let list: Vec<Value> = raw.iter().map(|it| {
                        let mut row = file_item(it);
                        row["recordId"] = json!(text(&it["record_id"]));
                        row["pdirName"] = json!(text(&it["pdir_name"]));
                        row["moveDeepRecycleAt"] = json!(number(&it["move_deep_recycle_at"], 0));
                        row["invisibleRemain"] = json!(number(&it["invisible_remain"], 0));
                        row
                    }).collect();
                    let total = [
                        &data["deep_recycle_stat"]["deep_recycle_count"],
                        &env["metadata"]["_total"],
                        &data["total"],
                    ]
                    .iter()
                    .filter(|v| !v.is_null())
                    .map(|v| number(v, -1))
                    .find(|&n| n >= 0)
                    .unwrap_or(-1);
                    let (effective_size, has_more) = page_metrics(&env, page, size, raw.len(), total);
                    let disabled = cfg_res.ok().and_then(|c| {
                        c["data"]["recycle"]["config_entries"].as_array().and_then(|arr| {
                            arr.iter().find(|e| e["config_entry"] == "deep_recycle_disable")
                                .map(|e| e["config_data"] == "true")
                        })
                    }).unwrap_or(false);
                    return Ok(json!({
                        "list": list,
                        "total": if total >= 0 { total } else { list.len() as i64 },
                        "size": effective_size,
                        "hasMore": has_more,
                        "serviceDisabled": disabled,
                    }));
                }
                // Note: Quark has no direct deep-recycle permanent-delete endpoint;
                // `deepRecycleRemove` calls `/1/clouddrive/file/deep_recycle/recover` with
                // `only_recycle: true`, moving records back to the standard recycle bin
                // (`movedToRecycle: true`) where they can be purged via `recycle.remove`.
                "deepRecycleRecover" | "deepRecycleRemove" => {
                    let records = collect_unique_ids(p["recordIds"].as_array(), 256)?;
                    let is_remove = action == "deepRecycleRemove";
                    let mut succeeded: Vec<(Vec<String>, Value)> = Vec::new();
                    let chunks: Vec<&[String]> = records.chunks(BATCH_CHUNK_SIZE).collect();
                    for (idx, chunk) in chunks.iter().enumerate() {
                        self.ensure_session(gen)?;
                        let body = if is_remove {
                            json!({"select_mode": 2, "record_list": chunk, "only_recycle": true})
                        } else {
                            json!({"select_mode": 2, "record_list": chunk, "lock_concurr_op": 1})
                        };
                        let res = match self
                            .post_in_session(gen, "/1/clouddrive/file/deep_recycle/recover", body)
                            .await
                        {
                            Ok(env) => accepted_checked(&env),
                            Err(e) => Err(e),
                        };
                        match res {
                            Ok(acc) => succeeded.push((chunk.to_vec(), acc)),
                            Err(e) => {
                                if succeeded.is_empty() {
                                    return Err(e);
                                }
                                let unprocessed: Vec<String> = chunks[idx + 1..]
                                    .iter()
                                    .flat_map(|c| c.iter().cloned())
                                    .collect();
                                let mut out = merge_accepted_batches(
                                    &succeeded,
                                    Some((chunk.to_vec(), unprocessed, &e)),
                                );
                                if out.get("taskId").is_none() {
                                    out["taskId"] = Value::Null;
                                }
                                if is_remove {
                                    out["movedToRecycle"] = json!(true);
                                }
                                return Ok(out);
                            }
                        }
                    }
                    let mut out = merge_accepted_batches(&succeeded, None);
                    out["ok"] = json!(true);
                    if out.get("taskId").is_none() {
                        out["taskId"] = Value::Null;
                    }
                    if is_remove {
                        out["movedToRecycle"] = json!(true);
                    }
                    return Ok(out);
                }
                "series" => {
                    let env = self.get_in_session(gen, "/1/clouddrive/series/list", &[
                        ("page", page.to_string()),
                        ("size", size.to_string()),
                        ("source", "save_as".into()),
                        ("sort", "updated_at:desc".into()),
                    ]).await?;
                    let data = &env["data"];
                    let raw = data["series_list"]
                        .as_array()
                        .filter(|a| !a.is_empty())
                        .or_else(|| data["list"].as_array())
                        .map(Vec::as_slice)
                        .unwrap_or_default();
                    let list: Vec<Value> = raw.iter().map(|s| {
                        let files: Vec<Value> = s["files"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .take(20)
                            .map(file_item)
                            .collect();
                        json!({
                            "seriesId": text(&s["series_id"]),
                            "title": text(&s["title"]),
                            "count": number(&s["series_cnt"], files.len() as i64),
                            "updatedAt": number(&s["update_time"], number(&s["recent_created_at"], 0)),
                            "files": files,
                        })
                    }).collect();
                    let total = number(&env["metadata"]["_total"], -1);
                    let (effective_size, has_more) = page_metrics(&env, page, size, raw.len(), total);
                    return Ok(json!({
                        "list": list,
                        "total": if total >= 0 { total } else { list.len() as i64 },
                        "size": effective_size,
                        "hasMore": has_more,
                    }));
                }
                "devices" => {
                    let backup_q = [("fetch_pad", "1".into()), ("fetch_smart", "1".into())];
                    let insight_q = [("feature", "crowd_id".into())];
                    let (dev_res, storage_res, backup_res, insight_res) = tokio::join!(
                        self.post_in_session(gen, "/1/clouddrive/device/list", json!({})),
                        self.get_in_session(gen, "/1/clouddrive/storage/device", &[]),
                        self.get_in_session(gen, "/1/clouddrive/backup/setting/list", &backup_q),
                        self.get_in_session(gen, "/1/clouddrive/user/insight", &insight_q),
                    );
                    let mut any_ok = false;
                    let mut last_error: Option<Error> = None;
                    let mut inspect = |res: Result<Value>| -> Result<Option<Value>> {
                        match res {
                            Ok(v) => {
                                any_ok = true;
                                Ok(Some(v))
                            }
                            Err(e) if matches!(e.code.as_str(), "NEED_LOGIN" | "ABORTED") => Err(e),
                            Err(e) => {
                                last_error = Some(e);
                                Ok(None)
                            }
                        }
                    };
                    let dev_val = inspect(dev_res)?;
                    let storage_val = inspect(storage_res)?;
                    let backup_val = inspect(backup_res)?;
                    let insight_val = inspect(insight_res)?;
                    self.ensure_session(gen)?;
                    if !any_ok {
                        return Err(last_error.unwrap_or_else(|| {
                            Error::new("SERVER", "无法读取设备与云端备份信息")
                        }));
                    }
                    let devices: Vec<Value> = dev_val
                        .and_then(|v| v["data"]["list"].as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .take(50)
                        .map(|d| json!({"name": text(&d["name"]), "uploadDm": text(&d["upload_dm"])}))
                        .collect();
                    let storage_by_device: Vec<Value> = storage_val
                        .and_then(|v| v["data"]["storage_data"].as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .take(20)
                        .map(|s| json!({
                            "name": text(&s["src_name"]),
                            "size": number(&s["size"], 0),
                            "count": number(&s["count"], 0),
                            "deviceCount": number(&s["device_count"], 0),
                        }))
                        .collect();
                    let backups: Vec<Value> = backup_val
                        .and_then(|v| v["data"]["backup_list"].as_array().cloned())
                        .unwrap_or_default()
                        .into_iter()
                        .take(50)
                        .map(|b| json!({
                            "id": text(&b["backup_id"]),
                            "name": if text(&b["name_v2"]).is_empty() { text(&b["name"]) } else { text(&b["name_v2"]) },
                            "deviceModel": text(&b["device_model"]),
                            "platform": text(&b["device_platform"]),
                            "fileCount": number(&b["file_count"], 0),
                            "size": number(&b["file_sum_byte"], number(&b["file_sum"], 0)),
                            "status": number(&b["backup_status"], 0),
                            "startedAt": number(&b["start_backup_at"], 0),
                        }))
                        .collect();
                    let insight = insight_val.map(|v| {
                        let d = &v["data"];
                        json!({
                            "backupStatus": text(&d["backup_status"]),
                            "backupDoc": number(&d["backup_doc"], 0),
                            "backupDir": number(&d["backup_dir"], 0),
                            "backupDesktop": number(&d["backup_desktop"], 0),
                            "backupDl": number(&d["backup_dl"], 0),
                        })
                    }).unwrap_or(Value::Null);
                    return Ok(json!({
                        "devices": devices,
                        "storageByDevice": storage_by_device,
                        "backups": backups,
                        "insight": insight,
                    }));
                }
                "docConvert" => {
                    let fid = arg(&p, "fid", 256)?;
                    let origin_type = arg(&p, "originType", 32)?.to_ascii_uppercase();
                    let raw_target_type = arg(&p, "targetType", 32)?.to_ascii_uppercase();
                    let target_type = match raw_target_type.as_str() {
                        "WORD" | "DOC" => "DOC",
                        "EXCEL" | "XLS" => "XLS",
                        "IMG" | "PAGE_IMG" => "PAGE_IMG",
                        "PPT" => "PPT",
                        "PDF" => "PDF",
                        "LONG_IMG" => "LONG_IMG",
                        "TXT" => "TXT",
                        _ => return Err(Error::new("INVALID_ARG", "暂不支持该文档转换格式")),
                    };
                    if !matches!(
                        origin_type.as_str(),
                        "PDF" | "WORD" | "DOC" | "DOCX" | "EXCEL" | "XLS" | "XLSX" | "PPT" | "PPTX" | "TXT"
                    ) {
                        return Err(Error::new("INVALID_ARG", "暂不支持该文档转换格式"));
                    }
                    let pwd = p["pwd"].as_str().map(str::trim).unwrap_or("");
                    let secret_tok = if p["secret"] == true {
                        Some(self.secret_token_in_session(gen)
                            .ok_or_else(|| Error::new("SECRET_LOCKED", "隐私空间已锁定，请先解锁"))?)
                    } else {
                        None
                    };
                    let extra: Vec<(&str, &str)> = secret_tok.as_deref()
                        .map(|t| vec![(crate::vault::SECRET_AUTH_HEADER, t)])
                        .unwrap_or_default();
                    let env = self.request_with_headers(
                        gen,
                        Method::POST,
                        "/1/clouddrive/doc/convert",
                        &[],
                        Some(json!({
                            "origin_fid": fid,
                            "origin_type": origin_type,
                            "target_type": target_type,
                            "pwd": pwd,
                        })),
                        &extra,
                    ).await?;
                    let data = &env["data"];
                    let target_fid = {
                        let direct = text(&data["fid"]);
                        if !direct.is_empty() {
                            direct
                        } else {
                            text(&data["save_as"]["save_as_top_fids"][0])
                        }
                    };
                    return Ok(json!({
                        "ok": true,
                        "taskId": text(&data["task_id"]),
                        "done": truth(&data["finish"]),
                        "targetFid": target_fid,
                    }));
                }
                "docConvertTask" => {
                    let task_id = arg(&p, "taskId", 128)?;
                    let retry = number(&p["retryIndex"], 0).clamp(0, 200);
                    let env = self.get_in_session(gen, "/1/clouddrive/task", &[
                        ("task_id", task_id.to_owned()),
                        ("retry_index", retry.to_string()),
                    ]).await?;
                    let data = &env["data"];
                    let target_fid = {
                        let direct = text(&data["fid"]);
                        if !direct.is_empty() {
                            direct
                        } else {
                            text(&data["save_as"]["save_as_top_fids"][0])
                        }
                    };
                    return Ok(json!({
                        "taskId": task_id,
                        "status": number(&data["status"], 0),
                        "progress": number(&data["progress"], 0),
                        "done": number(&data["status"], 0) == 2,
                        "failed": number(&data["status"], 0) == 3,
                        "targetFid": target_fid,
                    }));
                }
                _=>return Err(invalid())
            };
            self.ensure_session(gen)?;
            normalize(action,&out,page,size)
        }).await
    }
    fn local_library(
        &self,
        gen: u64,
        binding: &str,
        f: Feature,
        action: &str,
        p: &Value,
    ) -> Result<Value> {
        let (owner, scope) = {
            let s = self.lock_state();
            if s.session_generation != gen {
                return Err(Error::new("ABORTED", "登录已变化"));
            }
            let user = s.document["account"]["userId"]
                .as_str()
                .filter(|u| !u.is_empty())
                .unwrap_or(binding);
            (
                hex::encode(Sha256::digest(user.as_bytes())),
                hex::encode(Sha256::digest(format!("{binding}/{gen}"))),
            )
        };
        let key = f.key();
        let fid = if matches!(action, "pins" | "clearProgress") {
            ""
        } else {
            arg(p, "fid", 256)?
        };
        if matches!(action, "pins" | "layout" | "progress") {
            let s = self.lock_state();
            if s.session_generation != gen {
                return Err(Error::new("ABORTED", "登录已变化"));
            }
            let values = s.document["library"][&owner][key]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default();
            if action == "pins" {
                return Ok(json!({"list":values,"scope":scope}));
            }
            let found = values.iter().find(|v| {
                v["fid"] == fid && (action != "progress" || v["version"] == p["version"])
            });
            return Ok(json!({"value":found,"scope":scope}));
        }
        if p["scope"] != scope {
            return Err(Error::new("ABORTED", "此操作属于上一次登录"));
        }
        let record = match action {
            "pin" => Some(json!({"fid":fid,"name":arg(p,"name",1024)?,"dir":true})),
            "setLayout" => {
                let sort = arg(p, "sortBy", 60)?;
                let (col, order) = sort
                    .strip_prefix("file_type:asc,")
                    .and_then(|s| s.split_once(':'))
                    .ok_or_else(invalid)?;
                if !matches!(col, "updated_at" | "file_name" | "size")
                    || !matches!(order, "asc" | "desc")
                    || !matches!(p["viewMode"].as_str(), Some("grid" | "list"))
                {
                    return Err(invalid());
                }
                Some(json!({"fid":fid,"sortBy":sort,"viewMode":p["viewMode"]}))
            }
            "saveProgress" => {
                let seconds = p["seconds"]
                    .as_f64()
                    .filter(|v| (0.0..=604800.0).contains(v))
                    .ok_or_else(invalid)?;
                (seconds>=1.).then(||json!({"fid":fid,"version":p["version"].as_str().unwrap_or("").chars().take(96).collect::<String>(),"seconds":seconds}))
            }
            _ => None,
        };
        let mut overflow = false;
        self.update_in_session_if_changed(gen, |doc| {
            if !f.enabled(&crate::session::settings(doc)) {
                return false;
            }
            let slot = &mut doc["library"][&owner][key];
            let mut list = slot.as_array().cloned().unwrap_or_default();
            if action == "clearProgress" {
                list.clear();
            } else {
                list.retain(|v| v["fid"] != fid);
            }
            if let Some(entry) = record {
                if action == "pin" && list.len() >= 100 {
                    overflow = true;
                    return false;
                }
                list.insert(0, entry);
                list.truncate(300);
            }
            if slot.as_array() == Some(&list) {
                return false;
            }
            *slot = Value::Array(list);
            true
        })?;
        if overflow {
            return Err(Error::new(
                "LIMIT",
                "本机最多固定 100 个文件夹，请先取消固定一项",
            ));
        }
        Ok(json!({"ok":true}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::features;
    #[test]
    fn normalized_lists_strip_private_links_and_secret_fields() {
        let item = json!({"fid":"a","file_name":"readme","file_type":1,"file_local_path":"private","preview_url":"private"});
        for (action, data) in [
            (
                "recent",
                json!({"list":[{"files":[item,item]}],"last_page":false,"next_query_cursor":{"max_tm":42,"log_page":1,"group_ids":[]}}),
            ),
            ("saved", json!({"list":[{"file_info":item}]})),
            ("content", json!({"list":[item]})),
            ("common", json!([item])),
        ] {
            let out = normalize(action, &json!({"data":data}), 1, 40).unwrap();
            assert_eq!(out["list"].as_array().unwrap().len(), 1);
            assert_eq!(out["list"][0]["fid"], "a");
            assert!(!out.to_string().contains("private"));
            assert_eq!(out["hasMore"], action == "recent");
            if action == "recent" {
                assert_eq!(out["cursor"]["max_tm"], 42);
            }
        }
        let link = share_item(
            &json!({"title":"sample","stoken":"private","share_url":"https://pan.quark.cn/s/test?secret=private#private"}),
        );
        assert_eq!(link["url"], "https://pan.quark.cn/s/test");
        assert!(!link.to_string().contains("private"));
        for u in [
            "https://example.com/s/abcd",
            "https://user@pan.quark.cn/s/example",
            "http://pan.quark.cn/s/test",
            "https://pan.quark.cn/s/foo/bar",
        ] {
            assert!(share_item(&json!({"share_url":u}))["url"].is_null());
        }
        assert!(normalize("common", &json!({}), 1, 40).is_err());
        assert!(normalize("expiry", &json!({}), 1, 40).is_err());
    }

    #[tokio::test]
    async fn tools_default_closed_and_follow_parent_revocation() {
        let d = tempfile::tempdir().unwrap();
        let core = Core::open(d.path()).unwrap();
        assert_eq!(Feature::ALL.len(), 28);
        for action in [
            "pins", "common", "shares", "recent", "saved", "created", "content", "expiry",
            "layout", "scan", "digest", "progress", "starred", "shareUpdates",
            "deepRecycle", "series", "devices",
        ] {
            assert_eq!(
                core.library(json!({"action":action}))
                    .await
                    .unwrap_err()
                    .code,
                "FEATURE_DISABLED"
            );
        }
        assert_eq!(
            core.library(json!({"action":"invalid"}))
                .await
                .unwrap_err()
                .code,
            "INVALID_ARG"
        );
        let active = core
            .apply_feature_settings(features::preset("advanced").unwrap())
            .await
            .unwrap();
        assert!(Feature::Playlist.enabled(&active));
        assert!(Feature::Gallery.enabled(&active));
        assert!(!Feature::Keepalive.enabled(&active));
        let off = core
            .apply_feature_settings(
                json!({"mediaPlayback":false,"imagePreview":false,"documentPreview":false}),
            )
            .await
            .unwrap();
        for f in [
            Feature::Resume,
            Feature::Playlist,
            Feature::Subtitles,
            Feature::Gallery,
        ] {
            assert!(!f.enabled(&off));
        }
        for n in ["file.docx", "file.pdf", "file.vtt"] {
            assert_eq!(
                core.preview_open(json!({"fid":"a","name":n,"subtitle":true}))
                    .await
                    .unwrap_err()
                    .code,
                "FEATURE_DISABLED"
            );
        }
    }

    #[tokio::test]
    async fn local_records_are_versioned_scoped_and_durable() {
        let d = tempfile::tempdir().unwrap();
        let c = Core::open(d.path()).unwrap();
        c.set_settings(features::preset("advanced").unwrap())
            .unwrap();
        let cookies = json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]);
        c.replace_cookies(cookies.clone()).unwrap();
        let scope = c.library(json!({"action":"pins"})).await.unwrap()["scope"].clone();
        let pin = json!({"action":"pin","fid":"1","name":"Private fixture","scope":scope});
        for _ in 0..2 {
            c.library(pin.clone()).await.unwrap();
        }
        c.library(json!({"action":"setLayout","fid":"1","sortBy":"file_type:asc,size:desc","viewMode":"grid","scope":scope})).await.unwrap();
        assert!(c.library(json!({"action":"setLayout","fid":"1","sortBy":"bad","viewMode":"grid","scope":scope})).await.is_err());
        c.library(
            json!({"action":"saveProgress","fid":"x","version":"1","seconds":60,"scope":scope}),
        )
        .await
        .unwrap();
        drop(c);
        let c = Core::open(d.path()).unwrap();
        let saved = c.library(json!({"action":"pins"})).await.unwrap();
        assert_eq!(saved["list"].as_array().unwrap().len(), 1);
        assert_eq!(
            c.library(json!({"action":"layout","fid":"1"}))
                .await
                .unwrap()["value"]["viewMode"],
            "grid"
        );
        assert_eq!(
            c.library(json!({"action":"progress","fid":"x","version":"1"}))
                .await
                .unwrap()["value"]["seconds"],
            60.
        );
        assert!(c
            .library(json!({"action":"progress","fid":"x","version":"2"}))
            .await
            .unwrap()["value"]
            .is_null());
        c.library(json!({"action":"clearProgress","scope":saved["scope"]}))
            .await
            .unwrap();
        assert!(c
            .library(json!({"action":"progress","fid":"x","version":"1"}))
            .await
            .unwrap()["value"]
            .is_null());
        c.replace_cookies(cookies).unwrap();
        assert_eq!(c.library(pin).await.unwrap_err().code, "ABORTED");
        assert_eq!(
            c.library(json!({"action":"pins"})).await.unwrap()["list"],
            json!([])
        );
    }
}
