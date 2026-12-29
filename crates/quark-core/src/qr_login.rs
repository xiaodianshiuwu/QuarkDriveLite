use crate::{
    api_url, envelope_error, files, fresh_binding, network_error, qr, read_json_bounded,
    reuse_or_mint_binding, server_uid, session, Core, Error, Result, QR_WEB_USER_AGENT,
};
use reqwest::{header, Url};
use serde_json::{json, Value};
use std::time::Duration;

pub(crate) struct QrFlowState {
    pub(crate) flow_id: u64,
    pub(crate) token: String,
    pub(crate) created_at: std::time::Instant,
    pub(crate) jar: Value,
    pub(crate) service_ticket: Option<String>,
    pub(crate) exchanging: bool,
    pub(crate) exchanged: Option<(Value, Value, String, String)>,
    pub(crate) unknown_status_count: u8,
}

fn zeroize_secret_string(secret: &mut String) {
    // SAFETY: String buffer is valid writable memory of len bytes.
    unsafe {
        for b in secret.as_bytes_mut() {
            std::ptr::write_volatile(b, 0);
        }
    }
    secret.clear();
}

impl Drop for QrFlowState {
    fn drop(&mut self) {
        if let Some(ref mut st) = self.service_ticket {
            zeroize_secret_string(st);
        }
    }
}

struct QrExchangeGuard {
    core: Core,
    flow_id: u64,
    token: String,
}

impl Drop for QrExchangeGuard {
    fn drop(&mut self) {
        let mut state = self.core.lock_state();
        if let Some(a) = state.active_qr.as_mut() {
            if a.flow_id == self.flow_id && a.token == self.token {
                a.exchanging = false;
            }
        }
    }
}

/// One verified QR login awaiting atomic commit after active transfers are paused.
pub struct QrVerifiedLogin {
    _guard: QrExchangeGuard,
    flow_id: u64,
    token: String,
    cookies: Value,
    uid: String,
    nick: String,
}

/// Outcome of `Core::qr_poll_verified`: either a non-committing state response or a verified login ready to commit.
pub enum QrPollOutcome {
    State(Value),
    Ready(QrVerifiedLogin),
}


impl Core {
    pub(crate) fn qr_cancel(&self, params: &Value) -> Value {
        let mut state = self.lock_state();
        let tok = params["token"].as_str().map(str::trim).filter(|s| !s.is_empty());
        let flow_id = params["flowId"].as_u64();
        let force = params["force"] == true;
        let should_clear = match (&state.active_qr, tok, flow_id) {
            (None, _, _) => false,
            (Some(_), _, _) if force => true,
            (Some(cur), Some(t), Some(fid)) => cur.token == t && cur.flow_id == fid,
            (Some(cur), Some(t), None) => cur.token == t,
            (Some(cur), None, Some(fid)) => cur.flow_id == fid,
            (Some(_), None, None) => true,
        };
        if should_clear || force || (tok.is_none() && flow_id.is_none()) {
            state.next_qr_flow_id = state.next_qr_flow_id.wrapping_add(1);
            state.active_qr = None;
        }
        json!({ "canceled": should_clear })
    }

    pub(crate) fn reserve_qr_flow(&self) -> u64 {
        let mut state = self.lock_state();
        state.next_qr_flow_id = state.next_qr_flow_id.wrapping_add(1).max(1);
        state.active_qr = None;
        state.next_qr_flow_id
    }

    pub(crate) fn activate_qr(&self, flow_id: u64, token: &str, jar: Value) -> Result<()> {
        {
            let mut state = self.lock_state();
            if flow_id != state.next_qr_flow_id {
                return Err(Error::new("ABORTED", "本轮扫码已结束"));
            }
            state.active_qr = Some(QrFlowState {
                flow_id,
                token: token.to_owned(),
                created_at: std::time::Instant::now(),
                jar,
                service_ticket: None,
                exchanging: false,
                exchanged: None,
                unknown_status_count: 0,
            });
        }
        Ok(())
    }

    pub fn qr_start(&self) -> impl std::future::Future<Output = Result<Value>> + '_ {
        // Reserve before the first await. A slow reply must not supersede a newer QR.
        let flow_id = self.reserve_qr_flow();
        self.start_reserved_qr(flow_id)
    }

    async fn start_reserved_qr(&self, flow_id: u64) -> Result<Value> {
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut url = Url::parse("https://uop.quark.cn/cas/ajax/getTokenForQrcodeLogin")
            .map_err(|_| Error::new("SERVER", "登录服务地址无效"))?;
        url.query_pairs_mut()
            .append_pair("client_id", "532")
            .append_pair("v", "1.2")
            .append_pair("request_id", &request_id);
        let mut resp = self
            .inner
            .client
            .get(url)
            .header(header::USER_AGENT, QR_WEB_USER_AGENT)
            .header(header::REFERER, "https://pan.quark.cn/")
            .header(header::ORIGIN, "https://pan.quark.cn")
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(network_error)?;
        if !resp.status().is_success() {
            return Err(Error::new("SERVER", "无法获取扫码登录令牌，请稍后重试"));
        }
        let set_cookies: Vec<String> = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok().map(str::to_owned))
            .collect();
        let body = read_json_bounded(&mut resp, 2 * 1024 * 1024, "扫码登录令牌响应").await?;
        let token = body["data"]["members"]["token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::new("SERVER", "无法解析扫码登录令牌"))?;
        let mut jar = json!({ "cookies": [] });
        session::merge_set_cookie_for_host(
            &mut jar,
            &set_cookies,
            "uop.quark.cn",
            "/cas/ajax/getTokenForQrcodeLogin",
            false,
        );
        self.activate_qr(flow_id, token, jar)?;
        let mut token_url = Url::parse("https://su.quark.cn/4_eMHBJ")
            .map_err(|_| Error::new("SERVER", "二维码链接构造失败"))?;
        token_url.query_pairs_mut().append_pair("token", token);
        let qr_url = format!(
            "{}&client_id=532&ssb=weblogin&uc_param_str=&uc_biz_str=S:custom|OPT:SAREA@0|OPT:IMMERSIVE@1|OPT:BACK_BTN_STYLE@0",
            token_url.as_str()
        );
        let svg = qr::render_svg(&qr_url)
            .map_err(|_| Error::new("SERVER", "二维码渲染失败"))?;
        Ok(json!({
            "token": token,
            "flowId": flow_id,
            "requestId": request_id,
            "qrSvg": svg,
            "expiresInSec": 180,
        }))
    }

    pub(crate) async fn qr_poll(&self, params: &Value) -> Result<Value> {
        match self.qr_poll_verified(params).await? {
            QrPollOutcome::State(state) => Ok(state),
            QrPollOutcome::Ready(verified) => self.commit_qr_login(verified),
        }
    }

    /// Poll a QR login flow and verify the exchanged session WITHOUT mutating the
    /// active account yet, so hosts can acquire their account write lock and pause
    /// active transfers cleanly before calling `commit_qr_login`.
    pub async fn qr_poll_verified(&self, params: &Value) -> Result<QrPollOutcome> {
        let token = params["token"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(|| Error::new("INVALID_ARG", "缺少有效的扫码登录令牌"))?;
        let requested_flow_id = params["flowId"].as_u64();
        let request_id = params["requestId"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned)
            .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());

        let (flow_id, mut jar, cached_st, cached_exchanged, mut exchange_guard) = {
            let mut state = self.lock_state();
            let Some(active) = state.active_qr.as_mut() else {
                return Ok(QrPollOutcome::State(json!({ "state": "canceled" })));
            };
            if active.token != token
                || requested_flow_id.is_some_and(|fid| fid != active.flow_id)
            {
                return Ok(QrPollOutcome::State(json!({ "state": "canceled" })));
            }
            let max_age = if active.service_ticket.is_some() || active.exchanged.is_some() {
                Duration::from_secs(300)
            } else {
                Duration::from_secs(180)
            };
            if active.created_at.elapsed() >= max_age {
                state.active_qr = None;
                return Ok(QrPollOutcome::State(json!({ "state": "expired" })));
            }
            if active.exchanging {
                // Another poll is already exchanging/verifying this single-use CAS ticket.
                return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
            }
            let flow_id = active.flow_id;
            let guard = if active.service_ticket.is_some() || active.exchanged.is_some() {
                active.exchanging = true;
                Some(QrExchangeGuard {
                    core: self.clone(),
                    flow_id,
                    token: token.to_owned(),
                })
            } else {
                None
            };
            (
                flow_id,
                active.jar.clone(),
                active.service_ticket.clone(),
                active.exchanged.clone(),
                guard,
            )
        };

        let (mut candidate_doc, info_body, info_cookie_summary, sent_cookie_summary) =
            if let Some(exchanged) = cached_exchanged {
                exchanged
            } else {
                let st = if let Some(existing_st) = cached_st {
                    existing_st
                } else {
                    let mut url =
                        Url::parse("https://uop.quark.cn/cas/ajax/getServiceTicketByQrcodeToken")
                            .map_err(|_| Error::new("SERVER", "登录服务地址无效"))?;
                    url.query_pairs_mut()
                        .append_pair("client_id", "532")
                        .append_pair("v", "1.2")
                        .append_pair("token", token)
                        .append_pair("request_id", &request_id);
                    let uop_cookie = session::cookie_header_for_url(&jar, &url);
                    let mut req = self
                        .inner
                        .client
                        .get(url)
                        .header(header::USER_AGENT, QR_WEB_USER_AGENT)
                        .header(header::REFERER, "https://pan.quark.cn/")
                        .header(header::ORIGIN, "https://pan.quark.cn")
                        .header(header::ACCEPT, "application/json, text/plain, */*")
                        .timeout(Duration::from_secs(8));
                    if !uop_cookie.is_empty() {
                        if let Ok(mut hv) = header::HeaderValue::from_str(&uop_cookie) {
                            hv.set_sensitive(true);
                            req = req.header(header::COOKIE, hv);
                        }
                    }
                    let mut resp = req.send().await.map_err(network_error)?;
                    if !resp.status().is_success() {
                        return Err(Error::new("SERVER", "轮询扫码状态失败，请稍后重试"));
                    }
                    let poll_cookies: Vec<String> = resp
                        .headers()
                        .get_all(header::SET_COOKIE)
                        .iter()
                        .filter_map(|h| h.to_str().ok().map(str::to_owned))
                        .collect();
                    session::merge_set_cookie_for_host(
                        &mut jar,
                        &poll_cookies,
                        "uop.quark.cn",
                        "/cas/ajax/getServiceTicketByQrcodeToken",
                        false,
                    );
                    let body = read_json_bounded(&mut resp, 2 * 1024 * 1024, "扫码状态响应").await?;
                    let status_code = body["status"].as_i64().unwrap_or(0);
                    match status_code {
                        50004001 => {
                            let mut state = self.lock_state();
                            match state.active_qr.as_mut() {
                                Some(a) if a.flow_id == flow_id && a.token == token => {
                                    if !a.exchanging && a.service_ticket.is_none() && a.exchanged.is_none() {
                                        a.jar = jar;
                                        a.unknown_status_count = 0;
                                    }
                                }
                                _ => return Ok(QrPollOutcome::State(json!({ "state": "canceled" }))),
                            }
                            return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
                        }
                        50004002..=50004004 => {
                            let mut state = self.lock_state();
                            if state.active_qr.as_ref().is_some_and(|a| {
                                a.flow_id == flow_id
                                    && a.token == token
                                    && !a.exchanging
                                    && a.service_ticket.is_none()
                                    && a.exchanged.is_none()
                            }) {
                                state.active_qr = None;
                            } else if state.active_qr.as_ref().is_some_and(|a| {
                                a.flow_id == flow_id && a.token == token
                            }) {
                                return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
                            }
                            return Ok(QrPollOutcome::State(json!({ "state": "expired" })));
                        }
                        2000000 => {
                            let ticket = body["data"]["members"]["service_ticket"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .ok_or_else(|| Error::new("SERVER", "扫码确认成功但缺少服务票据"))?
                                .to_owned();
                            let mut state = self.lock_state();
                            match state.active_qr.as_mut() {
                                Some(a) if a.flow_id == flow_id && a.token == token => {
                                    if a.exchanging || a.exchanged.is_some() {
                                        return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
                                    }
                                    a.jar = jar.clone();
                                    a.unknown_status_count = 0;
                                    a.service_ticket = Some(ticket.clone());
                                    a.exchanging = true;
                                }
                                _ => return Ok(QrPollOutcome::State(json!({ "state": "canceled" }))),
                            }
                            exchange_guard = Some(QrExchangeGuard {
                                core: self.clone(),
                                flow_id,
                                token: token.to_owned(),
                            });
                            ticket
                        }
                        other => {
                            let exceeded = {
                                let mut state = self.lock_state();
                                match state.active_qr.as_mut() {
                                    Some(a) if a.flow_id == flow_id && a.token == token => {
                                        if a.exchanging || a.service_ticket.is_some() || a.exchanged.is_some() {
                                            return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
                                        }
                                        a.jar = jar;
                                        a.unknown_status_count =
                                            a.unknown_status_count.saturating_add(1);
                                        if a.unknown_status_count >= 3 {
                                            state.active_qr = None;
                                            true
                                        } else {
                                            false
                                        }
                                    }
                                    _ => return Ok(QrPollOutcome::State(json!({ "state": "canceled" }))),
                                }
                            };
                            if exceeded {
                                let mut err = Error::new(
                                    "SERVER",
                                    format!("扫码服务返回异常状态（{other}），请刷新二维码重试"),
                                );
                                err.biz_code = Some(other);
                                return Err(err);
                            }
                            return Ok(QrPollOutcome::State(json!({ "state": "waiting" })));
                        }
                    }
                };

                let mut info_url = Url::parse("https://pan.quark.cn/account/info")
                    .map_err(|_| Error::new("SERVER", "账号交换地址无效"))?;
                info_url
                    .query_pairs_mut()
                    .append_pair("st", &st)
                    .append_pair("lw", "scan");
                let jar_cookie_for_info = session::cookie_header_for_url(&jar, &info_url);
                let mut info_req = self
                    .inner
                    .client
                    .get(info_url)
                    .header(header::USER_AGENT, QR_WEB_USER_AGENT)
                    .header(header::REFERER, "https://pan.quark.cn/")
                    .header(header::ORIGIN, "https://pan.quark.cn")
                    .header(header::ACCEPT, "application/json, text/plain, */*")
                    .timeout(Duration::from_secs(20));
                if !jar_cookie_for_info.is_empty() {
                    if let Ok(mut hv) = header::HeaderValue::from_str(&jar_cookie_for_info) {
                        hv.set_sensitive(true);
                        info_req = info_req.header(header::COOKIE, hv);
                    }
                }
                let mut info_resp = info_req.send().await.map_err(network_error)?;
                if !info_resp.status().is_success() {
                    return Err(Error::new("SERVER", "扫码凭证交换失败，请稍后重试"));
                }
                let set_cookies: Vec<String> = info_resp
                    .headers()
                    .get_all(header::SET_COOKIE)
                    .iter()
                    .filter_map(|h| h.to_str().ok().map(str::to_owned))
                    .collect();
                let info_body =
                    read_json_bounded(&mut info_resp, 2 * 1024 * 1024, "扫码账号响应").await?;
                if info_body.get("success") != Some(&Value::Bool(true))
                    || info_body.get("data").is_none_or(Value::is_null)
                {
                    let mut state = self.lock_state();
                    if state
                        .active_qr
                        .as_ref()
                        .is_some_and(|a| a.flow_id == flow_id && a.token == token)
                    {
                        state.active_qr = None;
                    }
                    return Err(Error::new(
                        "NEED_LOGIN",
                        "扫码凭证交换未返回有效账号信息，请刷新二维码重试",
                    ));
                }
                let info_cookie_summary = {
                    let names = session::summarize_set_cookie_names(&set_cookies);
                    if names.is_empty() {
                        "none".to_owned()
                    } else {
                        names.join(",")
                    }
                };
                session::merge_set_cookie_for_host(
                    &mut jar,
                    &set_cookies,
                    "pan.quark.cn",
                    "/account/info",
                    true,
                );
                let filtered_cookies: Vec<Value> = jar["cookies"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["domain"].as_str() != Some("uop.quark.cn"))
                    .cloned()
                    .collect();
                let candidate_doc = json!({
                    "cookies": session::normalize_external(Value::Array(filtered_cookies))?,
                });
                let cfg_url_check = api_url("/1/clouddrive/config", &[])?;
                let sent_cookie_names =
                    session::cookie_names_for_path(&candidate_doc, cfg_url_check.path());
                let sent_cookie_summary = if sent_cookie_names.is_empty() {
                    "none".to_owned()
                } else {
                    sent_cookie_names.join(",")
                };
                let cfg_cookie_check =
                    session::cookie_header_for_path(&candidate_doc, cfg_url_check.path());
                let has_session_cookie = sent_cookie_names
                    .iter()
                    .any(|entry| !entry.starts_with("_UP_"));
                if cfg_cookie_check.is_empty() || !has_session_cookie {
                    let mut state = self.lock_state();
                    if state
                        .active_qr
                        .as_ref()
                        .is_some_and(|a| a.flow_id == flow_id && a.token == token)
                    {
                        state.active_qr = None;
                    }
                    return Err(Error::new(
                        "NEED_LOGIN",
                        format!(
                            "扫码登录未获得有效网盘 Cookie，请重试（回传: {info_cookie_summary}; 发送: {sent_cookie_summary}）"
                        ),
                    ));
                }
                // Cache the exchanged jar & clear the single-use CAS ticket so a transient
                // /1/clouddrive/config error retries cleanly without replaying the spent `st`.
                {
                    let mut state = self.lock_state();
                    match state.active_qr.as_mut() {
                        Some(a) if a.flow_id == flow_id && a.token == token => {
                            if let Some(ref mut spent) = a.service_ticket {
                                zeroize_secret_string(spent);
                            }
                            a.service_ticket = None;
                            a.exchanged = Some((
                                candidate_doc.clone(),
                                info_body.clone(),
                                info_cookie_summary.clone(),
                                sent_cookie_summary.clone(),
                            ));
                        }
                        _ => return Ok(QrPollOutcome::State(json!({ "state": "canceled" }))),
                    }
                }
                (
                    candidate_doc,
                    info_body,
                    info_cookie_summary,
                    sent_cookie_summary,
                )
            };

        let cfg_url = api_url("/1/clouddrive/config", &[])?;
        let cfg_cookie = session::cookie_header_for_path(&candidate_doc, cfg_url.path());

        // B05: Verify the newly exchanged session against /1/clouddrive/config BEFORE committing.
        let mut cfg_hv = header::HeaderValue::from_str(&cfg_cookie)
            .map_err(|_| Error::new("NEED_LOGIN", "扫码登录 Cookie 格式无效"))?;
        cfg_hv.set_sensitive(true);
        let mut cfg_resp = self
            .inner
            .client
            .get(cfg_url)
            .timeout(Duration::from_secs(15))
            .header(header::REFERER, "https://pan.quark.cn/")
            .header(header::ORIGIN, "https://pan.quark.cn")
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .header(header::COOKIE, cfg_hv)
            .send()
            .await
            .map_err(network_error)?;
        let cfg_status = cfg_resp.status().as_u16();
        let cfg_set_cookies: Vec<String> = cfg_resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok().map(str::to_owned))
            .collect();
        let cfg_env = read_json_bounded(&mut cfg_resp, 2 * 1024 * 1024, "扫码会话校验响应")
            .await
            .map_err(|mut e| {
                e.http_status = Some(cfg_status);
                e
            })?;
        if let Some(mut error) = envelope_error(cfg_status, &cfg_env) {
            error.http_status = Some(cfg_status);
            if error.code == "NEED_LOGIN" {
                let mut state = self.lock_state();
                if state
                    .active_qr
                    .as_ref()
                    .is_some_and(|a| a.flow_id == flow_id && a.token == token)
                {
                    state.active_qr = None;
                }
            }
            error.message = format!(
                "{}（回传: {info_cookie_summary}; 发送: {sent_cookie_summary}）",
                error.message
            );
            return Err(error);
        }
        if !cfg_set_cookies.is_empty() {
            session::merge_set_cookie(&mut candidate_doc, &cfg_set_cookies, "/1/clouddrive/config");
        }
        if files::number(&cfg_env["code"], -1) != 0
            || !cfg_env["data"].is_object()
            || session::cookie_header(&candidate_doc).is_empty()
        {
            return Err(Error::new("NEED_LOGIN", "扫码登录未能确认网盘会话，请重试"));
        }
        let normalized = candidate_doc["cookies"].take();
        let uid = qr_user_id(&info_body, &cfg_env)?;
        let nick = ["nickname", "nickName", "name"]
            .iter()
            .find_map(|k| {
                info_body["data"][*k]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| "quark".to_owned());

        let guard = exchange_guard.unwrap_or(QrExchangeGuard {
            core: self.clone(),
            flow_id,
            token: token.to_owned(),
        });
        Ok(QrPollOutcome::Ready(QrVerifiedLogin {
            _guard: guard,
            flow_id,
            token: token.to_owned(),
            cookies: normalized,
            uid,
            nick,
        }))
    }

    pub fn commit_qr_login(&self, verified: QrVerifiedLogin) -> Result<Value> {
        let QrVerifiedLogin {
            _guard,
            flow_id,
            token,
            cookies: normalized,
            uid,
            nick,
        } = verified;
        {
            let mut state = self.lock_state();
            if !state
                .active_qr
                .as_ref()
                .is_some_and(|a| a.flow_id == flow_id && a.token == token)
            {
                return Ok(json!({ "state": "canceled" }));
            }
            let mut next = state.document.clone();
            let binding = if !uid.is_empty() {
                reuse_or_mint_binding(&mut next, &uid)
            } else {
                fresh_binding()
            };
            next["cookies"] = normalized;
            next["expired"] = json!(false);
            next["account"] = json!({ "userId": uid, "nickname": nick });
            if next["accountBinding"] != binding {
                next["fastDownloadBinding"] = Value::Null;
            }
            next["accountBinding"] = json!(binding);
            next["savedAt"] = json!(session::now_ms());
            state.store.write(&next)?;
            state.document = next;
            for grant in state.previews.drain(..) {
                grant.revoke();
            }
            state.session_generation = state.session_generation.wrapping_add(1);
            state.member_requests = Default::default();
            state.active_qr = None;
            state.next_qr_flow_id = state.next_qr_flow_id.wrapping_add(1);
            state.active_coupon = None;
            state.secret_token = None;
        }
        drop(_guard);
        let account = self.call_status();
        Ok(json!({
            "state": "ok",
            "verified": true,
            "fastCredReady": account["fastCredReady"],
            "account": account,
        }))
    }

}

pub(crate) fn qr_user_id(profile: &Value, config: &Value) -> Result<String> {
    let uid = server_uid(profile);
    let drive_uid = server_uid(config);
    if !uid.is_empty() && !drive_uid.is_empty() && uid != drive_uid {
        return Err(Error::new("NEED_LOGIN", "扫码账号与网盘账号不一致，请重试"));
    }
    Ok(if uid.is_empty() { drive_uid } else { uid })
}

#[cfg(test)]
pub(crate) fn test_verified_login(core: &Core, flow_id: u64, token: &str) -> QrVerifiedLogin {
    QrVerifiedLogin {
        _guard: QrExchangeGuard {
            core: core.clone(),
            flow_id,
            token: token.to_owned(),
        },
        flow_id,
        token: token.to_owned(),
        cookies: json!([{"name": "__pus", "value": "qr-new", "domain": "quark.cn", "path": "/"}]),
        uid: "qr-uid-2".to_owned(),
        nick: "qr-user".to_owned(),
    }
}

