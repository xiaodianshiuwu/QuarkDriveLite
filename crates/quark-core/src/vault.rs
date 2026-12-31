//! Privacy Space (`secret.*`) and Cloud Offline Download (`offline.*`) modular features.
//!
//! Security invariants:
//! - Privacy Space tokens live strictly in process memory (`Core` state), bound to
//!   `session_generation`, and are NEVER persisted to `session.bin` or exposed to JS.
//! - Account logout, account switch, manual lock, or disabling `Feature::PrivacySpace`
//!   immediately clears the in-memory token and revokes any active privacy previews.

use crate::{
    features::Feature,
    files::{
        accepted_checked, file_item, merge_accepted_batches, number, page_metrics, text, truth,
        BATCH_CHUNK_SIZE,
    },
    wg, Core, Error, Result,
};
use reqwest::Method;
use serde_json::{json, Value};
use std::collections::HashSet;

pub(crate) const PRIVACY_ROOT_FID: &str = "2";
pub(crate) const SECRET_AUTH_HEADER: &str = "X-U-Drive-Secret-Auth";

fn invalid(msg: &str) -> Error {
    Error::new("INVALID_ARG", msg)
}

fn locked_err() -> Error {
    Error::new("SECRET_LOCKED", "隐私空间已锁定，请先输入隐私密码解锁")
}

fn sanitize_id(raw: Option<&str>, max_len: usize) -> Option<&str> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= max_len && !s.contains('\0'))
}

fn sanitize_offline_url(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 8192 || trimmed.chars().any(|c| c.is_control()) {
        return Err(invalid("请输入有效的离线下载链接（支持 magnet / http / https / ed2k / ftp）"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if !(lower.starts_with("magnet:?")
        || lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("ed2k://")
        || lower.starts_with("ftp://")
        || lower.starts_with("thunder://"))
    {
        return Err(invalid("仅支持 magnet / http / https / ed2k / ftp / thunder 链接"));
    }
    Ok(trimmed.to_owned())
}

impl Core {
    pub(crate) fn secret_token_in_session(&self, generation: u64) -> Option<String> {
        let state = self.lock_state();
        if state.session_generation != generation {
            return None;
        }
        state
            .secret_token
            .as_ref()
            .filter(|(g, tok)| *g == generation && !tok.is_empty())
            .map(|(_, tok)| tok.clone())
    }

    pub(crate) fn set_secret_token(&self, generation: u64, token: String) -> Result<()> {
        let mut state = self.lock_state();
        if state.session_generation != generation {
            return Err(Error::new("ABORTED", "账号已切换，请重新解锁隐私空间"));
        }
        state.secret_token = Some((generation, token));
        Ok(())
    }

    pub(crate) fn clear_secret_token(&self) {
        let mut state = self.lock_state();
        state.secret_token = None;
        state.previews.retain(|g| {
            if g.secret {
                g.revoke();
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn clear_secret_token_in_session(&self, generation: u64) {
        let mut state = self.lock_state();
        if state.session_generation != generation {
            return;
        }
        state.secret_token = None;
        state.previews.retain(|g| {
            if g.secret {
                g.revoke();
                false
            } else {
                true
            }
        });
    }

    pub(crate) async fn secret_call(&self, method: &str, params: Value) -> Result<Value> {
        let generation = self.request_generation(&params)?;
        self.run_feature(Feature::PrivacySpace, async {
            self.account_key()
                .ok_or_else(|| Error::new("NEED_LOGIN", "请先登录夸克网盘"))?;
            self.ensure_session(generation)?;
            match method {
                "secret.status" => {
                    let env = self
                        .post_in_session(
                            generation,
                            "/1/clouddrive/secret/check/register",
                            json!({ "fetch_has_secret_file": 1 }),
                        )
                        .await?;
                    let data = &env["data"];
                    let unlocked = self.secret_token_in_session(generation).is_some();
                    Ok(json!({
                        "hasRegister": truth(&data["has_register"]),
                        "hasSecretFile": truth(&data["has_secret_file"]),
                        "unlocked": unlocked,
                    }))
                }
                "secret.lock" => {
                    self.clear_secret_token();
                    Ok(json!({ "ok": true, "unlocked": false }))
                }
                "secret.login" => {
                    let pwd = params["password"]
                        .as_str()
                        .or_else(|| params["secretPwd"].as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control))
                        .ok_or_else(|| invalid("请输入隐私空间密码"))?;
                    let plain = serde_json::to_string(&json!({ "secret_pwd": pwd }))
                        .map_err(|_| Error::new("SYSTEM", "隐私登录参数编码失败"))?;
                    let encoded = wg::encrypt_b64(&plain);
                    let res = self
                        .request_wg(
                            generation,
                            "/1/clouddrive/secret/v2/login",
                            &[],
                            encoded,
                            "text/plain",
                        )
                        .await;
                    let env = match res {
                        Ok(v) => v,
                        Err(e) => {
                            let mapped = match e.biz_code {
                                Some(35004) => Error::new("RATE_LIMIT", "隐私空间密码输错次数过多，请 5 分钟后再试"),
                                Some(35002) => Error::new("SECRET_NOT_SET", "当前账号尚未设置隐私空间密码，请先在夸克网盘开启隐私空间"),
                                _ => e,
                            };
                            return Err(mapped);
                        }
                    };
                    let data = &env["data"];
                    if !truth(&data["succ"]) {
                        return Err(Error::new("SECRET_AUTH_FAILED", "隐私空间密码不正确，请重试"));
                    }
                    let token = data["token"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| Error::new("SERVER", "服务端未返回隐私空间访问凭证"))?;
                    self.set_secret_token(generation, token.to_owned())?;
                    Ok(json!({ "ok": true, "unlocked": true }))
                }
                "secret.list" => {
                    let token = self.secret_token_in_session(generation).ok_or_else(locked_err)?;
                    let pdir_fid = sanitize_id(params["pdirFid"].as_str(), 256)
                        .unwrap_or(PRIVACY_ROOT_FID);
                    let page = number(&params["page"], 1).clamp(1, 10000);
                    let size = number(&params["size"], 50).clamp(1, 200);
                    let sort = params["sort"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| {
                            !s.is_empty()
                                && s.len() <= 64
                                && s.bytes()
                                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b':' | b','))
                        })
                        .unwrap_or("file_type:asc,updated_at:desc");
                    let query = [
                        ("pdir_fid", pdir_fid.to_owned()),
                        ("_page", page.to_string()),
                        ("_size", size.to_string()),
                        ("_fetch_total", "1".into()),
                        ("_fetch_sub_dirs", "0".into()),
                        ("_sort", sort.to_owned()),
                        ("fetch_all_file", "1".into()),
                        ("fetch_risk_file_name", "1".into()),
                    ];
                    let env = match self
                        .request_with_headers(
                            generation,
                            Method::GET,
                            "/1/clouddrive/file/sort",
                            &query,
                            None,
                            &[(SECRET_AUTH_HEADER, token.as_str())],
                        )
                        .await
                    {
                        Ok(v) => v,
                        Err(e) if e.biz_code == Some(24005) => {
                            self.clear_secret_token_in_session(generation);
                            return Err(locked_err());
                        }
                        Err(e) => return Err(e),
                    };
                    let raw = env["data"]["list"].as_array().ok_or_else(|| {
                        Error::new("SERVER", "隐私空间响应缺少文件列表，请刷新重试")
                    })?;
                    let list: Vec<Value> = raw
                        .iter()
                        .map(|item| {
                            let mut row = file_item(item);
                            row["secret"] = json!(true);
                            row["nameSpace"] = json!(number(&item["name_space"], 2));
                            row
                        })
                        .collect();
                    let total = number(&env["metadata"]["_total"], -1);
                    let (effective_size, has_more) =
                        page_metrics(&env, page, size, raw.len(), total);
                    Ok(json!({
                        "list": list,
                        "total": total,
                        "page": page,
                        "size": effective_size,
                        "hasMore": has_more,
                        "pdirFid": pdir_fid,
                    }))
                }
                "secret.move" => {
                    let mut seen = HashSet::new();
                    let fids: Vec<String> = params["fids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| sanitize_id(v.as_str(), 256).map(str::to_owned))
                        .filter(|id| seen.insert(id.clone()))
                        .collect();
                    if fids.is_empty() {
                        return Err(invalid("请选择要移入或移出隐私空间的文件"));
                    }
                    let remove_from_secret = params["direction"].as_str() == Some("out")
                        || params["removeFromSecret"] == true;
                    let to_pdir_fid = if remove_from_secret {
                        sanitize_id(params["toPdirFid"].as_str(), 256).unwrap_or("0")
                    } else {
                        sanitize_id(params["toPdirFid"].as_str(), 256).unwrap_or(PRIVACY_ROOT_FID)
                    };
                    let direction = if remove_from_secret { "out" } else { "in" };
                    let mut succeeded: Vec<(Vec<String>, Value)> = Vec::new();
                    let chunks: Vec<&[String]> = fids.chunks(BATCH_CHUNK_SIZE).collect();
                    for (idx, chunk) in chunks.iter().enumerate() {
                        self.ensure_session(generation)?;
                        let body = json!({
                            "action_type": "2",
                            "to_pdir_fid": to_pdir_fid,
                            "filelist": chunk,
                            "exclude_fids": [],
                            "check_bind_phone": true,
                            "isToRemoveFromPrivacySpace": remove_from_secret,
                            "lock_concurr_op": 1,
                        });
                        let req_res = if remove_from_secret {
                            match self.secret_token_in_session(generation) {
                                Some(token) => match self
                                    .request_with_headers(
                                        generation,
                                        Method::POST,
                                        "/1/clouddrive/secret/file/move",
                                        &[],
                                        Some(body),
                                        &[(SECRET_AUTH_HEADER, token.as_str())],
                                    )
                                    .await
                                {
                                    Ok(v) => accepted_checked(&v),
                                    Err(e) if e.biz_code == Some(24005) => {
                                        self.clear_secret_token_in_session(generation);
                                        Err(locked_err())
                                    }
                                    Err(e) => Err(e),
                                },
                                None => Err(locked_err()),
                            }
                        } else {
                            match self
                                .post_in_session(generation, "/1/clouddrive/secret/file/move", body)
                                .await
                            {
                                Ok(v) => accepted_checked(&v),
                                Err(e) => Err(e),
                            }
                        };
                        match req_res {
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
                                out["toPdirFid"] = json!(to_pdir_fid);
                                out["direction"] = json!(direction);
                                return Ok(out);
                            }
                        }
                    }
                    let mut out = merge_accepted_batches(&succeeded, None);
                    out["ok"] = json!(true);
                    if out.get("taskId").is_none() {
                        out["taskId"] = Value::Null;
                    }
                    out["toPdirFid"] = json!(to_pdir_fid);
                    out["direction"] = json!(direction);
                    Ok(out)
                }
                _ => Err(invalid("未知隐私空间方法")),
            }
        })
        .await
    }

    pub(crate) async fn offline_call(&self, method: &str, params: Value) -> Result<Value> {
        let generation = self.request_generation(&params)?;
        self.run_feature(Feature::OfflineDownload, async {
            self.account_key()
                .ok_or_else(|| Error::new("NEED_LOGIN", "请先登录夸克网盘"))?;
            self.ensure_session(generation)?;
            match method {
                "offline.targetDir" => {
                    let primary = self
                        .post_in_session(
                            generation,
                            "/1/clouddrive/file/system_path",
                            json!({ "scene": "offline_bt", "init": true }),
                        )
                        .await;
                    match primary {
                        Ok(env) => {
                            let dir = if env["data"]["dir"].is_object() {
                                &env["data"]["dir"]
                            } else {
                                &env["data"]
                            };
                            let fid = text(&dir["fid"]);
                            if !fid.is_empty() {
                                let exists = if env["data"]["exists"].is_null() {
                                    true
                                } else {
                                    truth(&env["data"]["exists"])
                                };
                                return Ok(json!({
                                    "fid": fid,
                                    "name": text(&dir["file_name"]),
                                    "pdirFid": text(&dir["pdir_fid"]),
                                    "exists": exists,
                                }));
                            }
                        }
                        Err(e) if matches!(e.code.as_str(), "NEED_LOGIN" | "ABORTED") => {
                            return Err(e);
                        }
                        Err(_) => {}
                    }
                    let env = self
                        .get_in_session(generation, "/1/clouddrive/offline/save_to/target_dir", &[])
                        .await?;
                    let dir = &env["data"]["dir"];
                    Ok(json!({
                        "fid": text(&dir["fid"]),
                        "name": text(&dir["file_name"]),
                        "pdirFid": text(&dir["pdir_fid"]),
                        "exists": truth(&env["data"]["exists"]),
                    }))
                }
                "offline.parse" => {
                    let url = sanitize_offline_url(params["url"].as_str().unwrap_or(""))?;
                    let payload = json!({
                        "url": url,
                        "fid": "",
                        "token": "",
                        "parse_mode": 0,
                        "conflict_mode": 4,
                        "auto_download": false,
                    });
                    let plain = serde_json::to_string(&payload)
                        .map_err(|_| Error::new("SYSTEM", "离线链接编码失败"))?;
                    let encoded = wg::encrypt_b64(&plain);
                    let env = self
                        .request_wg(
                            generation,
                            "/1/clouddrive/offline/download/parse",
                            &[],
                            encoded,
                            "application/json",
                        )
                        .await?;
                    let data = &env["data"];
                    let files: Vec<Value> = data["files"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(500)
                        .map(|f| {
                            json!({
                                "name": text(&f["file_name"]).if_empty_then(|| text(&f["name"])),
                                "size": number(&f["size"], 0),
                                "dir": truth(&f["dir"]) || number(&f["file_type"], 1) == 0,
                                "index": number(&f["index"], 0),
                                "path": text(&f["path"]),
                            })
                        })
                        .collect();
                    Ok(json!({
                        "token": text(&data["token"]),
                        "title": text(&data["title"]),
                        "totalSize": number(&data["total_size"], 0),
                        "finished": truth(&data["finished"]),
                        "asyncSaving": truth(&data["async_saving"]),
                        "files": files,
                    }))
                }
                "offline.submit" => {
                    let token = sanitize_id(params["token"].as_str(), 512)
                        .ok_or_else(|| invalid("请先解析离线链接"))?;
                    let pdir_fid = sanitize_id(params["pdirFid"].as_str(), 256).unwrap_or("0");
                    let payload = json!({
                        "token": token,
                        "entry": "download",
                        "pdir_fid": pdir_fid,
                        "auto_select": true,
                    });
                    let plain = serde_json::to_string(&payload)
                        .map_err(|_| Error::new("SYSTEM", "离线任务编码失败"))?;
                    let encoded = wg::encrypt_b64(&plain);
                    let env = self
                        .request_wg(
                            generation,
                            "/1/clouddrive/offline/download/submit",
                            &[],
                            encoded,
                            "application/json",
                        )
                        .await?;
                    let data = &env["data"];
                    Ok(json!({
                        "ok": true,
                        "taskId": text(&data["task_id"]),
                        "pdirFid": pdir_fid,
                    }))
                }
                "offline.tasks" => {
                    let env = self
                        .get_in_session(
                            generation,
                            "/1/clouddrive/task/current/list",
                            &[("_size", "50".into()), ("kkkk", "1".into())],
                        )
                        .await?;
                    let data = &env["data"];
                    let list: Vec<Value> = data["list"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .take(100)
                        .map(|t| {
                            json!({
                                "taskId": text(&t["task_id"]),
                                "title": text(&t["task_title"]).if_empty_then(|| text(&t["title"])),
                                "status": number(&t["status"], 0),
                                "progress": number(&t["progress"], 0),
                                "taskType": number(&t["task_type"], 0),
                                "size": number(&t["size"], 0),
                                "createdAt": number(&t["created_at"], 0),
                                "pdirFid": text(&t["save_as_top_fids"]),
                            })
                        })
                        .collect();
                    Ok(json!({
                        "list": list,
                        "jumpQueueRemain": number(&data["user_info"]["jump_queue_remain_count"], 0),
                    }))
                }
                _ => Err(invalid("未知离线下载方法")),
            }
        })
        .await
    }
}

trait StrExt {
    fn if_empty_then(self, f: impl FnOnce() -> String) -> String;
}

impl StrExt for String {
    fn if_empty_then(self, f: impl FnOnce() -> String) -> String {
        if self.is_empty() {
            f()
        } else {
            self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_url_validation_allows_standard_schemes_and_rejects_junk() {
        assert!(sanitize_offline_url("magnet:?xt=urn:btih:0123456789abcdef").is_ok());
        assert!(sanitize_offline_url("https://example.com/file.iso").is_ok());
        assert!(sanitize_offline_url("ed2k://|file|a.zip|123|ABC|/").is_ok());
        assert!(sanitize_offline_url("javascript:alert(1)").is_err());
        assert!(sanitize_offline_url("file:///etc/passwd").is_err());
        assert!(sanitize_offline_url("").is_err());
    }

    #[tokio::test]
    async fn secret_token_lives_only_in_memory_and_clears_on_lock_or_feature_disable() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path()).unwrap();
        let gen = core.session_generation();
        core.set_secret_token(gen, "secret-mem-token".into()).unwrap();
        assert_eq!(
            core.secret_token_in_session(gen).as_deref(),
            Some("secret-mem-token")
        );
        // Never persisted to session.bin
        let raw = std::fs::read(dir.path().join("session.bin")).unwrap_or_default();
        assert!(!String::from_utf8_lossy(&raw).contains("secret-mem-token"));
        core.clear_secret_token();
        assert!(core.secret_token_in_session(gen).is_none());

        // Enabling then disabling PrivacySpace must purge the in-memory secret token.
        core.call("settings.set", json!({ "privacySpace": true }))
            .await
            .unwrap();
        let gen2 = core.session_generation();
        core.set_secret_token(gen2, "secret-tok-2".into()).unwrap();
        assert!(core.secret_token_in_session(gen2).is_some());
        core.call("settings.set", json!({ "privacySpace": false }))
            .await
            .unwrap();
        assert!(core.secret_token_in_session(gen2).is_none());
    }

    #[tokio::test]
    async fn disabled_vault_and_offline_features_return_feature_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path()).unwrap();
        let err_secret = core
            .call("secret.status", json!({}))
            .await
            .expect_err("privacySpace is OFF by default");
        assert_eq!(err_secret.code, "FEATURE_DISABLED");

        let err_offline = core
            .call("offline.targetDir", json!({}))
            .await
            .expect_err("offlineDownload is OFF by default");
        assert_eq!(err_offline.code, "FEATURE_DISABLED");

        let err_deep = core
            .call("fs.library", json!({ "action": "deepRecycle" }))
            .await
            .expect_err("deepRecycle is OFF by default");
        assert_eq!(err_deep.code, "FEATURE_DISABLED");

        let err_series = core
            .call("fs.library", json!({ "action": "series" }))
            .await
            .expect_err("seriesView is OFF by default");
        assert_eq!(err_series.code, "FEATURE_DISABLED");

        let err_devices = core
            .call("fs.library", json!({ "action": "devices" }))
            .await
            .expect_err("deviceBackup is OFF by default");
        assert_eq!(err_devices.code, "FEATURE_DISABLED");

        let err_convert = core
            .call("fs.library", json!({ "action": "docConvert", "fid": "f1", "originType": "pdf", "targetType": "docx" }))
            .await
            .expect_err("docConvert is OFF by default");
        assert_eq!(err_convert.code, "FEATURE_DISABLED");
    }

    #[tokio::test]
    async fn logout_clears_secret_token() {
        let dir = tempfile::tempdir().unwrap();
        let core = Core::open(dir.path()).unwrap();
        let gen = core.session_generation();
        core.set_secret_token(gen, "secret-logout-tok".into()).unwrap();
        assert!(core.secret_token_in_session(gen).is_some());
        core.call("auth.logout", json!({})).await.unwrap();
        assert!(core.secret_token_in_session(gen).is_none());
        assert!(core.secret_token_in_session(core.session_generation()).is_none());
    }
}
