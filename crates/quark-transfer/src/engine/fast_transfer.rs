//! Current-account self-delivery fast transfer route (AGPL-3.0-only).
//! Never store a credential in the queue.
use crate::manager::TransferManager;
use quark_core::{Core, UC_PARAMS};
use reqwest::{header, Url};
use serde_json::{json, Value};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

type Outcome<T> = Result<T, &'static str>;
const LIST: &str = "/1/clouddrive/chat/conv/list";
const SEND: &str = "/1/clouddrive/chat/conv/msg/batch_send";
const ACQUIRE: &str = "/1/clouddrive/chat/conv/file/acquire_dl_token";
const MAX_REPLY: usize = 2 * 1024 * 1024;
pub(crate) struct FastLinkResult {
    pub(crate) url: String,
    pub(crate) dfi: String,
    pub(crate) token_ms: u64,
    pub(crate) size: Option<u64>,
    pub(crate) name: Option<String>,
    pub(crate) sha1: Option<String>,
    pub(crate) sha256: Option<String>,
}

pub(crate) enum FastOutcome {
    Ready(FastLinkResult),
    Fallback(&'static str),
}

// A display name or the first row can belong to someone else.
fn own_conversation(row: &Value) -> Option<String> {
    let mut typed_self = false;
    for field in ["conv_type", "conversation_type"] {
        if !row[field].is_null() {
            if row[field] != 3 && row[field] != "3" {
                return None;
            }
            typed_self = true;
        }
    }
    let is_self = match &row["is_self"] {
        Value::Null => typed_self,
        flag => flag == true || flag == 1 || flag == "1",
    };
    if !is_self {
        return None;
    }
    row["conversation_id"]
        .as_str()
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && !s.contains(char::is_whitespace)
                && !s.contains(char::is_control)
        })
        .map(str::to_owned)
}

fn unique_self_conversation(rows: &[Value]) -> Option<String> {
    let mut candidates = rows.iter().filter_map(own_conversation);
    let id = candidates.next()?;
    candidates.all(|next| next == id).then_some(id)
}

struct CachedRoute {
    generation: u64,
    route: Result<String, &'static str>,
    at: Instant,
}

impl CachedRoute {
    fn fresh(&self, generation: u64) -> bool {
        let ttl = match self.route {
            Ok(_) => 600,
            Err("fast_unauthorized") => 60,
            Err("fast_limited") => 60,
            Err(_) => 15,
        };
        generation == self.generation && self.at.elapsed() < Duration::from_secs(ttl)
    }
}

const DIRECT_TOKEN_DEFAULT_TTL: Duration = Duration::from_secs(6 * 3600);
const DIRECT_TOKEN_MAX_TTL: Duration = Duration::from_secs(24 * 3600);
const DIRECT_TOKEN_MIN_TTL: Duration = Duration::from_secs(5 * 60);
const DIRECT_TOKEN_SAFETY_MARGIN: Duration = Duration::from_secs(10 * 60);
const DIRECT_ACQUIRE_BACKOFF: Duration = Duration::from_secs(120);
const NO_FAST_BUCKET_TTL: Duration = Duration::from_secs(600);

/// In-memory-only fast transfer download token obtained without sending a self-chat message.
/// NEVER persisted to disk, checkpoints, queue JSON, or logs.
#[derive(Clone)]
struct CachedFastToken {
    generation: u64,
    token: String,
    expires_at: Instant,
}

impl CachedFastToken {
    fn is_fresh(&self, generation: u64, now: Instant) -> bool {
        self.generation == generation && now < self.expires_at
    }
}

struct FastTokenCacheState {
    direct_token: Option<CachedFastToken>,
    direct_backoff: Option<(u64, Instant)>,
    no_fast_bucket: Option<(u64, Instant)>,
}

impl FastTokenCacheState {
    fn new() -> Self {
        Self {
            direct_token: None,
            direct_backoff: None,
            no_fast_bucket: None,
        }
    }

    fn take_fresh_token(&mut self, generation: u64, now: Instant) -> Option<String> {
        if self
            .direct_token
            .as_ref()
            .is_some_and(|t| t.is_fresh(generation, now))
        {
            return self.direct_token.as_ref().map(|t| t.token.clone());
        }
        if self
            .direct_token
            .as_ref()
            .is_some_and(|t| t.generation != generation || now >= t.expires_at)
        {
            self.direct_token = None;
        }
        None
    }

    fn invalidate_token(&mut self, generation: u64) {
        if self
            .direct_token
            .as_ref()
            .is_some_and(|t| t.generation == generation)
        {
            self.direct_token = None;
        }
    }

    fn is_direct_backed_off(&self, generation: u64, now: Instant) -> bool {
        self.direct_backoff
            .is_some_and(|(g, until)| g == generation && now < until)
    }

    fn is_no_fast_bucket(&self, generation: u64, now: Instant) -> bool {
        self.no_fast_bucket
            .is_some_and(|(g, until)| g == generation && now < until)
    }

    fn mark_no_fast_bucket(&mut self, generation: u64, now: Instant) {
        self.no_fast_bucket = Some((generation, now + NO_FAST_BUCKET_TTL));
    }
}

fn should_skip_fast_for_tier(member_tier: &str) -> bool {
    member_tier.eq_ignore_ascii_case("SUPER_VIP")
        || member_tier.eq_ignore_ascii_case("EXP_SVIP")
        || member_tier.eq_ignore_ascii_case("Z_VIP")
}

fn parse_direct_token_ttl(data: &Value) -> Duration {
    let now_secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let raw_exp = data["expired_timestamp"]
        .as_u64()
        .or_else(|| data["expired_timestamp"].as_str()?.parse::<u64>().ok())
        .or_else(|| data["expire_time"].as_u64())
        .or_else(|| data["expire_time"].as_str()?.parse::<u64>().ok());
    let Some(mut exp_secs) = raw_exp else {
        return DIRECT_TOKEN_DEFAULT_TTL;
    };
    if exp_secs > 10_000_000_000 {
        exp_secs /= 1000;
    }
    let remaining = exp_secs.saturating_sub(now_secs);
    Duration::from_secs(remaining)
        .saturating_sub(DIRECT_TOKEN_SAFETY_MARGIN)
        .clamp(DIRECT_TOKEN_MIN_TTL, DIRECT_TOKEN_MAX_TTL)
}

fn direct_acquire_payload() -> Value {
    json!({
        "conversation_id": Value::Null,
        "conversation_type": 3,
        "msg_id": ""
    })
}

pub(crate) struct FastTransferSession {
    self_conv: Mutex<Option<CachedRoute>>,
    token_cache: Mutex<FastTokenCacheState>,
}

fn read_code(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| value.as_str()?.parse().ok())
}

fn classify_reply(status: u16, reply: Option<&Value>) -> Outcome<()> {
    let code = reply.and_then(|v| read_code(&v["code"]));
    match status {
        429 => Err("fast_limited"),
        401 | 403 => Err("fast_unauthorized"),
        200..=299 if matches!(code, Some(31001 | 31004)) => Err("fast_unauthorized"),
        200..=299
            if code == Some(0)
                && reply.is_some_and(|v| {
                    v["status"].is_null() || read_code(&v["status"]) == Some(200)
                }) =>
        {
            Ok(())
        }
        200..=299 => Err("fast_rejected"),
        _ => Err("http_err"),
    }
}

fn receipt(data: &Value, conv: &str, fid: &str) -> Outcome<String> {
    let err = "send_unconfirmed";
    let [row] = data["conversations"].as_array().ok_or(err)?.as_slice() else {
        return Err(err);
    };
    let [file] = row["file_list"].as_array().ok_or(err)?.as_slice() else {
        return Err(err);
    };
    let [msg] = data["send_msg_list"].as_array().ok_or(err)?.as_slice() else {
        return Err(err);
    };
    if msg["conversation_id"] != conv
        || read_code(&msg["conversation_type"]) != Some(3)
        || row["conversation_id"] != conv
        || file["fid"] != fid
        || read_code(&file["send_result"]["code"]) != Some(0)
    {
        return Err(err);
    }
    msg["store_msg_id"]
        .as_str()
        .map(str::to_owned)
        .or_else(|| msg["store_msg_id"].as_u64().map(|id| id.to_string()))
        .filter(|s| valid_id(s))
        .ok_or(err)
}

fn valid_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 256 && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

#[cfg(test)]
fn fast_marker(url: &str) -> Option<String> {
    let marker = valid_dfi_marker(url)?;
    matches!(marker.as_str(), "479" | "480").then_some(marker)
}

pub(crate) fn is_confirmed_fast_dfi(dfi: &str) -> bool {
    matches!(dfi, "479" | "480")
}

/// Accept a single numeric `dfi` query parameter on credential-free HTTPS URLs
/// so non-479/480 token-minted URLs (e.g. SUPER_VIP direct relays) are preserved
/// for reuse and telemetry rather than discarded as `fast_delivery_unknown`.
fn valid_dfi_marker(url: &str) -> Option<String> {
    let url = Url::parse(url).ok()?;
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let mut values = url
        .query_pairs()
        .filter(|(k, _)| k == "dfi")
        .map(|(_, v)| v);
    let marker = values.next()?;
    (values.next().is_none()
        && !marker.is_empty()
        && marker.len() <= 6
        && marker.bytes().all(|b| b.is_ascii_digit()))
    .then(|| marker.into_owned())
}

fn endpoint(path: &str) -> Outcome<Url> {
    if !matches!(path, LIST | SEND | ACQUIRE) {
        return Err("url_err");
    }
    let mut url = Url::parse("https://drive-social-api.quark.cn/").map_err(|_| "url_err")?;
    url.set_path(path);
    url.query_pairs_mut()
        .append_pair("pr", "ucpro")
        .append_pair("fr", "pc")
        .append_pair("uc_param_str", UC_PARAMS)
        .append_pair("device_model", &quark_core::device_model());
    Ok(url)
}

fn build_social_request(
    client: &reqwest::Client,
    url: Url,
    cookie: header::HeaderValue,
    body: &Value,
) -> reqwest::RequestBuilder {
    client
        .post(url)
        .header(header::REFERER, "https://pan.quark.cn/")
        .header(header::ORIGIN, "https://pan.quark.cn")
        .header(header::ACCEPT, "application/json, text/plain, */*")
        .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
        .header("sec-fetch-site", "same-site")
        .header("sec-fetch-mode", "cors")
        .header("sec-fetch-dest", "empty")
        .header(header::COOKIE, cookie)
        .timeout(Duration::from_secs(12))
        .json(body)
}

async fn social(
    core: &Core,
    generation: u64,
    path: &str,
    body: Value,
    token: &CancellationToken,
) -> Outcome<Value> {
    let url = endpoint(path)?;
    let cookie = core
        .shared_cookie_in_session(generation, &url)
        .ok_or("session_scope")?;
    let mut header = header::HeaderValue::from_str(&cookie).map_err(|_| "session_scope")?;
    header.set_sensitive(true);
    let req = build_social_request(&core.http_client(), url, header, &body);
    tokio::select! {
        biased;
        _ = token.cancelled() => Err("aborted"),
        result = async {
            core.ensure_session(generation).map_err(|_|"aborted")?;
            let mut resp=req.send().await.map_err(|_|"net_err")?;
            let status=resp.status().as_u16();
            if !resp.status().is_success() {classify_reply(status,None)?;}
            if resp.content_length().is_some_and(|n|n>MAX_REPLY as u64){return Err("json_err");}
            let mut bytes=Vec::new();
            while let Some(chunk)=resp.chunk().await.map_err(|_|"net_err")? {
                if bytes.len().saturating_add(chunk.len())>MAX_REPLY {return Err("json_err");}
                bytes.extend_from_slice(&chunk);
            }
            core.ensure_session(generation).map_err(|_|"aborted")?;
            let mut env=serde_json::from_slice::<Value>(&bytes).map_err(|_|"json_err")?;
            classify_reply(status,Some(&env))?;
            Ok(env["data"].take())
        } => result,
    }
}

impl FastTransferSession {
    pub(crate) fn new() -> Self {
        Self {
            self_conv: Mutex::new(None),
            token_cache: Mutex::new(FastTokenCacheState::new()),
        }
    }

    async fn acquire_direct_token(
        &self,
        core: &Core,
        generation: u64,
        token: &CancellationToken,
        force_refresh: bool,
    ) -> Outcome<(String, u64, bool)> {
        {
            let mut guard = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("aborted"),
                lock = self.token_cache.lock() => lock,
            };
            let now = Instant::now();
            if force_refresh {
                guard.invalidate_token(generation);
            } else if let Some(hit) = guard.take_fresh_token(generation, now) {
                return Ok((hit, 0, true));
            }
            if guard.is_direct_backed_off(generation, now) {
                return Err("direct_backed_off");
            }
        }
        let started = Instant::now();
        let res = social(core, generation, ACQUIRE, direct_acquire_payload(), token).await;
        let elapsed = started.elapsed().as_millis() as u64;
        match res {
            Ok(data) => {
                let Some(business) = data["token"]
                    .as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 16384)
                    .map(str::to_owned)
                else {
                    let mut guard = self.token_cache.lock().await;
                    guard.direct_backoff = Some((generation, Instant::now() + DIRECT_ACQUIRE_BACKOFF));
                    return Err("token_err");
                };
                let ttl = parse_direct_token_ttl(&data);
                let mut guard = self.token_cache.lock().await;
                guard.direct_token = Some(CachedFastToken {
                    generation,
                    token: business.clone(),
                    expires_at: Instant::now() + ttl,
                });
                guard.direct_backoff = None;
                Ok((business, elapsed, false))
            }
            Err(reason) => {
                if !matches!(reason, "aborted" | "session_scope" | "fast_unauthorized" | "fast_limited") {
                    let mut guard = self.token_cache.lock().await;
                    guard.direct_backoff = Some((generation, Instant::now() + DIRECT_ACQUIRE_BACKOFF));
                }
                Err(reason)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn acquire_legacy_self_delivery_token(
        &self,
        m: &TransferManager,
        id: &str,
        generation: u64,
        fid: &str,
        task_name: &str,
        task_id: &str,
        state: &str,
        token: &CancellationToken,
    ) -> Outcome<(String, u64)> {
        let core = &m.inner.core;
        if state == "pending" {
            return Err("send_unconfirmed");
        }
        let conv = self.ensure_self_conv(core, generation, token).await?;
        let msg = if state == "new" {
            // Persist the attempt *before* the only mutating request. If it was
            // interrupted we cannot know the outcome and must not replay it.
            if !transition(m, id, "new", "pending", generation).await? {
                return Err("send_unconfirmed");
            }
            let data = social(
                core,
                generation,
                SEND,
                json!({
                    "conversations":[{"conversation_id":conv,"conversation_type":3,"merge_file":0,
                        "file_list":[{"fid":fid,"content":task_name,
                            "client_extra":{"local_msg_id":task_id}}]}],
                    "return_msg_as_list":1,"support_error_code":["41060"]
                }),
                token,
            )
            .await?;
            let msg = receipt(&data, &conv, fid)?;
            if !transition(m, id, "pending", &format!("sent:{msg}"), generation).await? {
                return Err("send_unconfirmed");
            }
            msg
        } else {
            state
                .strip_prefix("sent:")
                .filter(|s| valid_id(s))
                .ok_or("send_unconfirmed")?
                .to_owned()
        };
        let started = Instant::now();
        let data = social(
            core,
            generation,
            ACQUIRE,
            json!({
                "conversation_id": conv, "conversation_type": 3, "msg_id": msg
            }),
            token,
        )
        .await?;
        let business = data["token"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 16384)
            .ok_or("token_err")?
            .to_owned();
        Ok((business, started.elapsed().as_millis() as u64))
    }

    #[allow(clippy::too_many_arguments)]
    async fn exchange_token_for_link(
        core: &Core,
        generation: u64,
        fid: &str,
        task_size_known: bool,
        task_size: u64,
        business: &str,
        token_ms: u64,
        token: &CancellationToken,
    ) -> Outcome<FastLinkResult> {
        let env = tokio::select! {
            biased;
            _ = token.cancelled() => return Err("aborted"),
            v = core.post_in_session(generation, "/1/clouddrive/file/download", json!({
                "fids":[fid],"support_error_code":["41060"],"dns_sw":"open","token":business
            })) => v.map_err(|_| "fast_link_err")?,
        };
        core.ensure_session(generation).map_err(|_| "aborted")?;
        let list = env["data"]
            .as_array()
            .or_else(|| env["data"]["list"].as_array())
            .ok_or("fast_link_err")?;
        let rec =
            super::download::select_download_record(list, fid).map_err(|_| "fast_link_err")?;
        let url = rec["download_url"]
            .as_str()
            .or_else(|| rec["url"].as_str())
            .ok_or("fast_link_err")?;
        let dfi = valid_dfi_marker(url).ok_or("fast_delivery_unknown")?;
        let size = rec["size"]
            .as_u64()
            .or_else(|| rec["size"].as_str()?.parse().ok());
        if task_size_known && size.is_some_and(|n| n != task_size) {
            return Err("fast_link_err");
        }
        let hash = |k: &str, len: usize| {
            rec[k]
                .as_str()
                .filter(|s| s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .map(str::to_ascii_lowercase)
        };
        Ok(FastLinkResult {
            url: url.to_owned(),
            dfi,
            token_ms,
            size,
            name: rec["file_name"]
                .as_str()
                .or_else(|| rec["name"].as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned),
            sha1: hash("sha1", 40),
            sha256: hash("sha256", 64),
        })
    }
    async fn ensure_self_conv(
        &self,
        core: &Core,
        generation: u64,
        token: &CancellationToken,
    ) -> Outcome<String> {
        let mut cached = tokio::select! {
            biased;
            _ = token.cancelled() => return Err("aborted"),
            lock = self.self_conv.lock() => lock,
        };
        core.ensure_session(generation).map_err(|_| "aborted")?;
        if let Some(hit) = cached.as_ref().filter(|v| v.fresh(generation)) {
            return hit.route.clone();
        }
        let data = social(
            core,
            generation,
            LIST,
            json!({
                "order_field":"msg_pos","order":"desc","size":1,"fetch_own_conversation":1,
                "fetch_admin_conversation":0,"fetch_user_count":1,"fetch_total":0,
                "filter_risk_conv":0,"fetch_extra_msg_types":[30009]
            }),
            token,
        )
        .await;
        let route = data.and_then(|v| {
            v["conversations"]
                .as_array()
                .and_then(|rows| unique_self_conversation(rows))
                .ok_or("conv_err")
        });
        if !token.is_cancelled() && !matches!(route, Err("aborted" | "session_scope")) {
            *cached = Some(CachedRoute {
                generation,
                route: route.clone(),
                at: Instant::now(),
            });
        }
        route
    }

    pub(crate) async fn mint_fast_download_link(
        &self,
        m: &TransferManager,
        id: &str,
        generation: u64,
        fid: &str,
        token: &CancellationToken,
    ) -> FastOutcome {
        match self.link(m, id, generation, fid, token).await {
            Ok(link) => FastOutcome::Ready(link),
            Err(reason) => FastOutcome::Fallback(reason),
        }
    }
    async fn link(
        &self,
        m: &TransferManager,
        id: &str,
        generation: u64,
        fid: &str,
        token: &CancellationToken,
    ) -> Outcome<FastLinkResult> {
        let core = &m.inner.core;
        let task = m.task(id).map_err(|_| "aborted")?;
        if !m.task_belongs_to_current_account(&task)
            || task.was_share
            || task.share_context.is_some()
            || task.fid.as_deref() != Some(fid)
            || task.kind != "download"
            || task.status != "running"
            || core.settings()["downloadChannel"] != "fast"
            || token.is_cancelled()
        {
            return Err("fast_not_selected");
        }
        let state = task.self_delivery.as_deref().ok_or("fast_not_selected")?;
        if should_skip_fast_for_tier(&core.member_tier()) {
            return Err("vip_direct_preferred");
        }
        {
            let guard = tokio::select! {
                biased;
                _ = token.cancelled() => return Err("aborted"),
                lock = self.token_cache.lock() => lock,
            };
            if guard.is_no_fast_bucket(generation, Instant::now()) {
                return Err("vip_direct_preferred");
            }
        }

        // L1 zero-pollution fast path: acquire a 90-day reusable token with `msg_id=""`
        // (zero `conv/list` and zero `batch_send` chat-stream pollution).
        let mut l1_attempted = false;
        match self.acquire_direct_token(core, generation, token, false).await {
            Ok((business, elapsed, from_cache)) => {
                l1_attempted = true;
                let mut res = Self::exchange_token_for_link(
                    core,
                    generation,
                    fid,
                    task.size_known,
                    task.size,
                    &business,
                    elapsed,
                    token,
                )
                .await;
                if res.is_err() && from_cache && !token.is_cancelled() {
                    if let Ok((fresh_tok, fresh_ms, _)) =
                        self.acquire_direct_token(core, generation, token, true).await
                    {
                        res = Self::exchange_token_for_link(
                            core,
                            generation,
                            fid,
                            task.size_known,
                            task.size,
                            &fresh_tok,
                            fresh_ms,
                            token,
                        )
                        .await;
                    }
                }
                if let Ok(fl) = res {
                    if !is_confirmed_fast_dfi(&fl.dfi) {
                        let mut guard = self.token_cache.lock().await;
                        guard.mark_no_fast_bucket(generation, Instant::now());
                    }
                    return Ok(fl);
                }
                if matches!(res, Err("aborted")) {
                    return res;
                }
            }
            Err(reason @ ("aborted" | "session_scope" | "fast_unauthorized" | "fast_limited")) => {
                return Err(reason);
            }
            Err(_) => {}
        }

        // L2 compatible fallback: only if L1 direct token failed/was rejected,
        // fall back to the legacy self-chat receipt flow.
        let _ = l1_attempted;
        let (business, elapsed) = self
            .acquire_legacy_self_delivery_token(
                m,
                id,
                generation,
                fid,
                &task.name,
                &task.id,
                state,
                token,
            )
            .await?;
        let fl = Self::exchange_token_for_link(
            core,
            generation,
            fid,
            task.size_known,
            task.size,
            &business,
            elapsed,
            token,
        )
        .await?;
        if !is_confirmed_fast_dfi(&fl.dfi) {
            let mut guard = self.token_cache.lock().await;
            guard.mark_no_fast_bucket(generation, Instant::now());
        }
        Ok(fl)
    }
}

async fn transition(
    m: &TransferManager,
    id: &str,
    from: &str,
    to: &str,
    generation: u64,
) -> Outcome<bool> {
    let (m, id, from, to) = (m.clone(), id.to_owned(), from.to_owned(), to.to_owned());
    tokio::task::spawn_blocking(move || {
        m.inner
            .core
            .ensure_session(generation)
            .map_err(|_| "aborted")?;
        let mut claimed = false;
        m.update_durable(&id, |task| {
            if task.self_delivery.as_deref() == Some(from.as_str())
                && (task.status == "running" || (from == "pending" && task.status == "paused"))
            {
                task.self_delivery = Some(to);
                claimed = true;
            }
        })
        .map_err(|_| "fast_state_err")?;
        Ok(claimed)
    })
    .await
    .map_err(|_| "fast_state_err")?
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn self_route_rejects_unrelated_or_ambiguous_recipients() {
        for c in [
            json!({"name":"发给自己","conversation_id":"not-self"}),
            json!({"conv_type":3,"is_self":false,"conversation_id":"not-self"}),
            json!({"conversation_id":"first"}),
            json!({"is_self":true,"conversation_id":"  "}),
            json!({"is_self":true,"conversation_id":"id x"}),
            json!({"is_self":true,"conv_type":2,"conversation_id":"conflict"}),
            json!({"conv_type":1,"conversation_type":3,"conversation_id":"conflict"}),
        ] {
            assert!(own_conversation(&c).is_none());
        }
        assert_eq!(
            own_conversation(&json!({"is_self":1,"conversation_id":"self"})).as_deref(),
            Some("self")
        );
        assert_eq!(
            own_conversation(&json!({"conversation_type":3,"conversation_id":"self"})).as_deref(),
            Some("self")
        );
    }

    #[test]
    fn multiple_distinct_self_targets_fail_closed() {
        let a = json!({"conversation_type":"3","conversation_id":"a"});
        let b = json!({"is_self":true,"conversation_id":"b"});
        let c = json!({"name":"self","conversation_id":"c"});
        assert_eq!(
            unique_self_conversation(&[a.clone(), c, a.clone()]).as_deref(),
            Some("a")
        );
        assert_eq!(unique_self_conversation(&[a, b]), None);
    }
    #[test]
    fn refusal_is_scoped_and_never_expires_the_drive() {
        assert_eq!(
            classify_reply(401, Some(&json!({"code":31004}))),
            Err("fast_unauthorized")
        );
        assert_eq!(
            classify_reply(200, Some(&json!({"code":"31004"}))),
            Err("fast_unauthorized")
        );
        assert_eq!(classify_reply(429, None), Err("fast_limited"));
        assert!(classify_reply(200, Some(&json!({}))).is_err());
        assert!(classify_reply(200, Some(&json!({"code":0}))).is_ok());
        assert!(endpoint("https://example.org/").is_err());
        let v = CachedRoute {
            generation: 1,
            route: Err("fast_unauthorized"),
            at: Instant::now(),
        };
        assert!(v.fresh(1));
        assert!(!v.fresh(2));
    }

    #[test]
    fn use_only_an_unambiguous_receipt_bound_to_our_file_and_conversation() {
        let mut data = json!({"conversations":[{"conversation_id":"self","file_list":[{"fid":"file","send_result":{"code":0}}]}],"send_msg_list":[{"conversation_id":"self","conversation_type":3,"store_msg_id":"ok"}]});
        assert_eq!(receipt(&data, "self", "file").unwrap(), "ok");
        assert!(receipt(&data, "other", "file").is_err());
        assert!(receipt(&data, "self", "other").is_err());
        data["send_msg_list"][0]["conversation_type"] = json!(2);
        assert!(receipt(&data, "self", "file").is_err());
    }

    #[test]
    fn classify_delivery_only_when_confirmed() {
        for marker in ["479", "480"] {
            assert_eq!(
                fast_marker(&format!("https://example.org/?dfi={marker}")).as_deref(),
                Some(marker)
            );
        }
        for url in [
            "https://example.org/?dfi=169",
            "https://example.org/?dfi=480&dfi=479",
            "http://example.org/?dfi=480",
            "https://example.org/",
        ] {
            assert!(fast_marker(url).is_none());
        }
        assert_eq!(valid_dfi_marker("https://example.org/?dfi=169").as_deref(), Some("169"));
        assert_eq!(valid_dfi_marker("https://example.org/?dfi=481").as_deref(), Some("481"));
        assert!(is_confirmed_fast_dfi("479") && is_confirmed_fast_dfi("480"));
        assert!(!is_confirmed_fast_dfi("169"));
        for bad in [
            "https://example.org/?dfi=abc",
            "https://example.org/?dfi=1234567",
            "https://example.org/?dfi=169&dfi=479",
            "https://user:pass@example.org/?dfi=169",
            "http://example.org/?dfi=169",
            "https://example.org/",
        ] {
            assert!(valid_dfi_marker(bad).is_none(), "should reject {bad}");
        }
    }

    #[test]
    fn direct_token_cache_respects_generation_expiry_and_tier_skip() {
        let now = Instant::now();
        let mut cache = FastTokenCacheState::new();
        cache.direct_token = Some(CachedFastToken {
            generation: 7,
            token: "synthetic-token".into(),
            expires_at: now + Duration::from_secs(600),
        });
        assert_eq!(
            cache.take_fresh_token(7, now).as_deref(),
            Some("synthetic-token")
        );
        // Switching session generation clears cached token immediately.
        assert!(cache.take_fresh_token(8, now).is_none());
        assert!(cache.direct_token.is_none());

        cache.mark_no_fast_bucket(8, now);
        assert!(cache.is_no_fast_bucket(8, now));
        assert!(!cache.is_no_fast_bucket(9, now));
        assert!(!cache.is_no_fast_bucket(8, now + NO_FAST_BUCKET_TTL + Duration::from_secs(1)));

        assert!(should_skip_fast_for_tier("SUPER_VIP"));
        assert!(should_skip_fast_for_tier("EXP_SVIP"));
        assert!(should_skip_fast_for_tier("Z_VIP"));
        assert!(should_skip_fast_for_tier("z_vip"));
        assert!(!should_skip_fast_for_tier("NORMAL"));
        assert!(!should_skip_fast_for_tier("UNKNOWN"));

        assert_eq!(
            direct_acquire_payload(),
            json!({"conversation_id": null, "conversation_type": 3, "msg_id": ""})
        );
    }

    #[test]
    fn social_request_includes_official_browser_headers() {
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let url = endpoint(ACQUIRE).unwrap();
        let cookie = header::HeaderValue::from_static("__pus=synthetic");
        let req = build_social_request(&client, url, cookie, &direct_acquire_payload())
            .build()
            .unwrap();
        let hdrs = req.headers();
        assert_eq!(hdrs.get(header::REFERER).unwrap(), "https://pan.quark.cn/");
        assert_eq!(hdrs.get(header::ORIGIN).unwrap(), "https://pan.quark.cn");
        assert_eq!(
            hdrs.get(header::ACCEPT).unwrap(),
            "application/json, text/plain, */*"
        );
        assert_eq!(
            hdrs.get(header::ACCEPT_LANGUAGE).unwrap(),
            "zh-CN,zh;q=0.9,en;q=0.8"
        );
        assert_eq!(hdrs.get("sec-fetch-site").unwrap(), "same-site");
        assert_eq!(hdrs.get("sec-fetch-mode").unwrap(), "cors");
        assert_eq!(hdrs.get("sec-fetch-dest").unwrap(), "empty");
        assert_eq!(hdrs.get(header::COOKIE).unwrap(), "__pus=synthetic");
    }
}
