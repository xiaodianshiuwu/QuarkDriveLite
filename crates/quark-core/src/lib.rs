//! Desktop-independent Quark API, encrypted session and settings.
pub mod diagnostics;
pub mod features;
pub mod preview;
mod library;
mod files;
pub mod hot_ui;
pub mod hub;
pub mod qr;
mod session;
mod share;
mod store;
pub mod tuning;
mod vault;
mod wg;

use features::{Activity, Feature};
use reqwest::{header, redirect::Policy, Client, Method, Url};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    fmt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

pub const API_ORIGIN: &str = "https://drive-pc.quark.cn";
pub const WEB_API_ORIGIN: &str = "https://drive.quark.cn";
#[cfg(target_os = "macos")]
pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.6723.191 Safari/537.36 QuarkPC/4.2.7.457 quark-cloud-drive/2.5.40 Channel/pckk_other_ch";
#[cfg(target_os = "windows")]
pub const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.6723.191 Safari/537.36 QuarkPC/4.2.7.457 quark-cloud-drive/2.5.40 Channel/pckk_other_ch";
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.6723.191 Safari/537.36 QuarkPC/4.2.7.457 quark-cloud-drive/2.5.40 Channel/pckk_other_ch";
/// `pan.quark.cn/account/info?st=...&lw=scan` silently skips CAS ticket exchange and returns
/// `{"success":true,"data":null}` with only `ctoken` when `User-Agent` contains `QuarkPC/` /
/// `quark-cloud-drive/`; web QR login steps must therefore identify as a standard desktop Chrome.
pub(crate) const QR_WEB_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";
pub const UC_PARAMS: &str = "dsdnfrpfbivesscpgimibtbmnijblauputogpintnwktprchmt";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Error {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub biz_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub io_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os_errno: Option<i32>,
}
impl Error {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            biz_code: None,
            http_status: None,
            io_kind: None,
            os_errno: None,
        }
    }
    pub fn with_io_kind(mut self, kind: impl Into<String>) -> Self {
        self.io_kind = Some(kind.into());
        self
    }
    pub fn with_os_errno(mut self, errno: i32) -> Self {
        self.os_errno = Some(errno);
        self
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}
impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn fresh_binding() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

mod keepalive;
mod qr_login;
pub use keepalive::{worth_consuming_coupon, KeepaliveScheduler};
pub use qr_login::{QrPollOutcome, QrVerifiedLogin};
use keepalive::critical_cookie_snapshot;
use qr_login::QrFlowState;

const BROWSER_PROFILE_URL: &str = "https://pan.quark.cn/desktop/account/userinfo";

#[derive(Clone)]
struct ActiveCoupon {
    accel_ratio: f64,
    expires_at_ms: i64,
    task_id: Option<String>,
}

/// One verified browser login. Never serialized or exposed to the renderer.
pub struct VerifiedLogin {
    generation: u64,
    cookies: Value,
    /// From the authenticated server response only. Empty means unconfirmed.
    uid: String,
}

#[derive(Clone)]
pub struct Core {
    pub(crate) inner: Arc<Inner>,
}
pub(crate) struct Inner {
    profile: PathBuf,
    pub(crate) client: Client,
    no_proxy: bool,
    #[cfg(test)]
    pub(crate) api_origin_override: Option<String>,
    #[cfg(test)]
    pub(crate) web_api_origin_override: Option<String>,
    state: Mutex<State>,
}
enum RequestBody<'a> {
    Json(&'a Value),
    Raw(&'a str, &'a str),
}

type MemberRequest = tokio::sync::OnceCell<Result<Value>>;

pub(crate) struct State {
    pub(crate) store: store::LocalStore,
    pub(crate) document: Value,
    pub(crate) session_generation: u64,
    pub(crate) member_requests: [Weak<MemberRequest>; 2],
    tuning: tuning::TuningProfile,
    pub(crate) next_qr_flow_id: u64,
    pub(crate) active_qr: Option<QrFlowState>,
    pub(crate) active_coupon: Option<ActiveCoupon>,
    pub(crate) secret_token: Option<(u64, String)>,
    pub(crate) previews: Vec<Arc<preview::Grant>>,
    feature_uses: [Weak<Activity>; Feature::ALL.len()],
}

impl Core {
    pub fn open(profile: impl AsRef<Path>) -> Result<Self> {
        Self::open_inner(profile, false)
    }
    /// Open Core with an HTTP client that bypasses environment/system proxies (for loopback tests).
    pub fn open_no_proxy(profile: impl AsRef<Path>) -> Result<Self> {
        Self::open_inner(profile, true)
    }
    #[cfg(test)]
    pub(crate) fn open_with_api_origin(profile: impl AsRef<Path>, origin: String) -> Result<Self> {
        let mut core = Self::open_inner(profile, true)?;
        Arc::get_mut(&mut core.inner).unwrap().api_origin_override = Some(origin);
        Ok(core)
    }
    #[cfg(test)]
    pub(crate) fn open_with_api_origins(
        profile: impl AsRef<Path>,
        origin: String,
        web_origin: String,
    ) -> Result<Self> {
        let mut core = Self::open_inner(profile, true)?;
        let inner = Arc::get_mut(&mut core.inner).unwrap();
        inner.api_origin_override = Some(origin);
        inner.web_api_origin_override = Some(web_origin);
        Ok(core)
    }
    fn open_inner(profile: impl AsRef<Path>, no_proxy: bool) -> Result<Self> {
        let profile = profile.as_ref().to_owned();
        let (store, mut document) = store::LocalStore::open(&profile)?;
        if document.as_object().is_some_and(|doc| doc.is_empty()) {
            document["settings"] = features::fresh_settings();
        }
        if session::retire_legacy_auth(&mut document) {
            store.write(&document)?;
        }
        let tuning = tuning::TuningProfile::load_from_dir(&profile);
        let mut builder = Client::builder()
            .user_agent(USER_AGENT)
            .redirect(Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .retry(reqwest::retry::never())
            .tcp_nodelay(true)
            .tcp_keepalive(Duration::from_secs(30))
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(Some(Duration::from_secs(20)))
            .http2_keep_alive_while_idle(true)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(128);
        if no_proxy {
            builder = builder.no_proxy();
        }
        let client = builder
            .build()
            .map_err(|_| Error::new("NETWORK", "网络客户端初始化失败"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                profile,
                client,
                no_proxy,
                #[cfg(test)]
                api_origin_override: None,
                #[cfg(test)]
                web_api_origin_override: None,
                state: Mutex::new(State {
                    store,
                    document,
                    session_generation: 0,
                    member_requests: Default::default(),
                    tuning,
                    next_qr_flow_id: 0,
                    active_qr: None,
                    active_coupon: None,
                    secret_token: None,
                    previews: Vec::new(),
                    feature_uses: Default::default(),
                }),
            }),
        })
    }
    pub(crate) fn lock_state(&self) -> std::sync::MutexGuard<'_, State> {
        self.inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    pub fn tuning(&self) -> tuning::TuningProfile {
        self.lock_state().tuning.clone()
    }
    pub fn apply_tuning(&self, patch: &Value) -> Result<tuning::TuningProfile> {
        let next = {
            let mut state = self.lock_state();
            let merged = tuning::TuningProfile::from_patch(&state.tuning, patch)?;
            if merged != state.tuning {
                merged.save_to_dir(&self.inner.profile)?;
                state.tuning = merged.clone();
            }
            merged
        };
        Ok(next)
    }
    pub fn reset_tuning(&self) -> Result<tuning::TuningProfile> {
        let defaults = tuning::TuningProfile::default();
        let mut state = self.lock_state();
        defaults.save_to_dir(&self.inner.profile)?;
        state.tuning = defaults.clone();
        Ok(defaults)
    }
    pub fn http_client(&self) -> Client {
        self.inner.client.clone()
    }
    pub fn is_no_proxy(&self) -> bool {
        self.inner.no_proxy
    }
    /// Strictly zero-PII normalized membership speed tier cached from `/1/clouddrive/member`.
    pub fn member_tier(&self) -> String {
        let state = self.lock_state();
        session::normalized_member_tier_token(
            state.document["account"]["memberTier"]
                .as_str()
                .unwrap_or(""),
        )
        .to_string()
    }
    pub fn profile_dir(&self) -> PathBuf {
        self.inner.profile.clone()
    }
    pub fn cookie_header(&self) -> String {
        session::cookie_header(&self.lock_state().document)
    }
    /// A CDN may receive only Cookies whose original host/domain and path match.
    /// HTTP, external hosts and URL userinfo always receive an empty header.
    pub fn cookie_header_for_url(&self, url: &Url) -> String {
        session::cookie_header_for_url(&self.lock_state().document, url)
    }
    pub fn earliest_critical_cookie_expiry_ms(&self) -> Option<i64> {
        session::earliest_critical_cookie_expiry_ms(&self.lock_state().document)
    }
    /// A single authenticated session. Never broaden a host-only cookie or
    /// mix credentials for different users when resolving a sibling service.
    pub fn shared_cookie_in_session(&self, generation: u64, url: &Url) -> Option<String> {
        let state = self.lock_state();
        if generation != state.session_generation || !session::fast_selected(&state.document) {
            return None;
        }
        session::shared_login_header(&state.document, url)
    }
    pub fn active_coupon_info(&self) -> Option<(f64, Option<String>)> {
        let mut state = self.lock_state();
        let now = session::now_ms();
        if let Some(c) = state.active_coupon.as_ref() {
            if c.expires_at_ms > now && c.accel_ratio > 0.0 {
                return Some((c.accel_ratio, c.task_id.clone()));
            }
        }
        state.active_coupon = None;
        None
    }
    fn account_key_in_doc(document: &Value) -> Option<String> {
        if session::account_state(document)["loggedIn"] != true {
            return None;
        }
        if let Some(binding) = document["accountBinding"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Some(format!("login:{binding}"));
        }
        document["account"]["userId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .map(|id| format!("quark:{id}"))
    }
    fn account_user_id_in_doc(document: &Value) -> Option<String> {
        if session::account_state(document)["loggedIn"] != true {
            return None;
        }
        document["account"]["userId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.len() <= 256)
            .map(str::to_owned)
    }
    /// Atomic snapshot of `(session_generation, account_key, account_user_id, member_tier)`
    /// captured under a single state lock so transfer scheduling cannot observe mixed accounts.
    pub fn session_snapshot(&self) -> (u64, Option<String>, Option<String>, String) {
        let state = self.lock_state();
        let generation = state.session_generation;
        let account_key = Self::account_key_in_doc(&state.document);
        let account_uid = Self::account_user_id_in_doc(&state.document);
        let member_tier = session::normalized_member_tier_token(
            state.document["account"]["memberTier"]
                .as_str()
                .unwrap_or(""),
        )
        .to_string();
        (generation, account_key, account_uid, member_tier)
    }
    pub fn account_user_id(&self) -> Option<String> {
        let state = self.lock_state();
        Self::account_user_id_in_doc(&state.document)
    }
    pub async fn flush_session_keepalive(&self) -> Result<Value> {
        let (generation, prev_expiry, prev_snapshot) = {
            let state = self.lock_state();
            if session::cookie_header(&state.document).is_empty() {
                return Ok(json!({ "ok": false, "alive": false, "refreshed": false }));
            }
            (
                state.session_generation,
                session::earliest_critical_cookie_expiry_ms(&state.document),
                critical_cookie_snapshot(&state.document),
            )
        };
        match self
            .get_in_session(generation, "/1/clouddrive/auth/pc/flush", &[])
            .await
        {
            Ok(_) => {}
            Err(e) if matches!(e.http_status, Some(404 | 405)) => {
                let _ = self
                    .get_in_session(generation, "/1/clouddrive/config", &[])
                    .await?;
            }
            Err(e) => return Err(e),
        }
        let (next_expiry, next_snapshot) = {
            let state = self.lock_state();
            if state.session_generation != generation {
                return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
            }
            (
                session::earliest_critical_cookie_expiry_ms(&state.document),
                critical_cookie_snapshot(&state.document),
            )
        };
        let expiry_extended = match (prev_expiry, next_expiry) {
            (Some(a), Some(b)) => b > a,
            (None, Some(_)) => true,
            _ => false,
        };
        let refreshed = expiry_extended || next_snapshot != prev_snapshot;
        Ok(json!({
            "ok": true,
            "alive": true,
            "refreshed": refreshed,
            "prevExpiryMs": prev_expiry,
            "nextExpiryMs": next_expiry,
        }))
    }
    /// A generation is valid only for this running Core instance. It changes on
    /// successful login replacement/logout, never during ordinary Cookie rotation.
    pub fn session_generation(&self) -> u64 {
        self.lock_state().session_generation
    }
    pub fn request_generation(&self, params: &Value) -> Result<u64> {
        match params.get("_expectedSessionGeneration") {
            None => Ok(self.session_generation()),
            Some(value) => {
                let generation = value.as_u64().ok_or_else(|| Error::new("INVALID_ARG", "账号会话参数无效"))?;
                self.ensure_session(generation)?;
                Ok(generation)
            }
        }
    }
    pub fn ensure_session(&self, generation: u64) -> Result<()> {
        if self.session_generation() != generation {
            Err(Error::new("ABORTED", "账号已切换，请重新执行操作"))
        } else {
            Ok(())
        }
    }
    /// Durable login binding. It survives process restarts and Cookie rotation;
    /// replacing a login intentionally prevents old tasks from crossing accounts.
    pub fn account_key(&self) -> Option<String> {
        let state = self.lock_state();
        Self::account_key_in_doc(&state.document)
    }
    /// Validate browser Cookie imports before sending them to the exact API host.
    pub fn cookies_for_api(cookies: Value) -> Result<String> {
        let normalized = session::normalize_external(cookies)?;
        Ok(session::cookie_header(&json!({"cookies": normalized})))
    }
    pub fn settings(&self) -> Value {
        session::settings_for_profile(&self.lock_state().document, Some(&self.inner.profile))
    }
    pub fn feature_revision(&self) -> u64 {
        self.inner.state.lock().unwrap().document["settings"]["featureRevision"]
            .as_u64().unwrap_or_default()
    }

    pub fn set_settings(&self, patch: Value) -> Result<Value> {
        self.store_settings(patch).map(|(settings, _)| settings)
    }

    pub async fn apply_feature_settings(&self, patch: Value) -> Result<Value> {
        let (settings, stopped) = self.store_settings(patch)?;
        for activity in stopped {
            activity.drain().await;
        }
        Ok(settings)
    }

    fn store_settings(&self, patch: Value) -> Result<(Value, Vec<Arc<Activity>>)> {
        if !patch.is_object() {
            return Err(Error::new("INVALID_ARG", "设置必须是对象"));
        }
        if let Some(raw_dir) = patch.get("downloadDir") {
            let dir = raw_dir
                .as_str()
                .ok_or_else(|| Error::new("INVALID_ARG", "下载目录必须是有效的绝对路径字符串"))?;
            session::validate_download_dir(dir)?;
        }
        let mut state = self.inner.state.lock().unwrap();
        if let Some(expected_gen) = patch.get("_expectedSessionGeneration") {
            let generation = expected_gen
                .as_u64()
                .ok_or_else(|| Error::new("INVALID_ARG", "账号会话参数无效"))?;
            if generation != state.session_generation {
                return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
            }
        }
        let before = session::settings_for_profile(&state.document, Some(&self.inner.profile));
        let selection = patch["downloadChannel"].as_str().map(str::to_owned);
        if selection.is_some() && patch.get("channelGeneration")
            .is_some_and(|g| g.as_u64() != Some(state.session_generation))
        {
            return Err(Error::new("ABORTED", "账号已切换，请重新选择下载通道"));
        }
        if selection.as_deref() == Some("fast")
            && (session::account_state(&state.document)["loggedIn"] != true
                || state.document["accountBinding"].as_str().is_none_or(str::is_empty))
        {
            return Err(Error::new("NEED_LOGIN", "请先登录网盘再开启快传"));
        }
        let mut merged = session::merge_settings(before.clone(), patch);
        let feature_changed = merged != before;
        let revision = before["featureRevision"].as_u64().unwrap_or_default();
        merged["featureRevision"] = json!(revision.saturating_add(u64::from(feature_changed)));
        let mut next = state.document.clone();
        match selection.as_deref() {
            Some("fast") => next["fastDownloadBinding"] = next["accountBinding"].clone(),
            Some("standard") => next["fastDownloadBinding"] = Value::Null,
            _ => {}
        }
        next["settings"] = merged.clone();
        next["savedAt"] = json!(session::now_ms());
        state.store.write(&next)?;
        state.document = next;
        if !Feature::PrivacySpace.enabled(&merged) {
            state.secret_token = None;
        }
        state.previews.retain(|g| {
            let keep = g.feature.enabled(&merged)
                && (!g.secret || Feature::PrivacySpace.enabled(&merged));
            if !keep {
                g.revoke();
            }
            keep
        });
        let mut stopped = Vec::new();
        for feature in Feature::ALL {
            if !feature.enabled(&merged) {
                if let Some(activity) = std::mem::take(&mut state.feature_uses[feature as usize]).upgrade() {
                    activity.cancel();
                    stopped.push(activity);
                }
            }
        }
        Ok((merged, stopped))
    }

    pub fn feature_enabled(&self, feature: Feature) -> bool {
        feature.enabled(&self.settings())
    }

    pub async fn run_feature<T>(
        &self, feature: Feature, task: impl std::future::Future<Output = Result<T>>,
    ) -> Result<T> {
        let activity = {
            let mut state = self.inner.state.lock().unwrap();
            if !feature.enabled(&session::settings_for_profile(&state.document, Some(&self.inner.profile))) {
                return Err(features::disabled());
            }
            let slot = &mut state.feature_uses[feature as usize];
            slot.upgrade().unwrap_or_else(|| {
                let activity = Arc::new(Activity::default());
                *slot = Arc::downgrade(&activity);
                activity
            })
        };
        activity.run(task).await
    }

    pub fn replace_cookies(&self, cookies: Value) -> Result<()> {
        let cookies = session::normalize_external(cookies)?;
        if session::cookie_header(&json!({"cookies": &cookies})).is_empty() {
            return Err(Error::new(
                "INVALID_ARG",
                "登录资料没有可用于夸克 API 的有效 Cookie",
            ));
        }
        self.update_state(None, true, |doc| {
            doc["cookies"] = cookies;
            doc["expired"] = json!(false);
            doc["account"] = Value::Null;
            doc["accountBinding"] = json!(fresh_binding());
            doc["fastDownloadBinding"] = Value::Null;
        })
    }
    /// Verify candidate browser/Web cookies against `/1/clouddrive/config` BEFORE mutating
    /// the persisted session (Q05), and preserve `accountBinding` for the same verified user (Q01).
    pub async fn verify_and_replace_cookies(&self, cookies: Value) -> Result<()> {
        let candidate = self.verify_login(cookies).await?;
        self.commit_login(candidate)
    }

    pub async fn verify_login(&self, cookies: Value) -> Result<VerifiedLogin> {
        let generation = self.session_generation();
        let candidate_cookies = session::normalize_external(cookies)?;
        if session::cookie_header(&json!({ "cookies": &candidate_cookies })).is_empty() {
            return Err(Error::new(
                "INVALID_ARG",
                "登录资料没有可用于夸克 API 的有效 Cookie",
            ));
        }
        let mut candidate_doc = json!({ "cookies": candidate_cookies });
        let url = self.build_api_url("/1/clouddrive/config", &[])?;
        let cookie_hdr = session::cookie_header_for_path(&candidate_doc, url.path());
        let mut cookie_val = header::HeaderValue::from_str(&cookie_hdr)
            .map_err(|_| Error::new("INVALID_ARG", "登录资料包含无效 Cookie"))?;
        cookie_val.set_sensitive(true);
        let mut response = self
            .inner
            .client
            .get(url)
            .timeout(Duration::from_secs(15))
            .header(header::REFERER, "https://pan.quark.cn/")
            .header(header::ORIGIN, "https://pan.quark.cn")
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
            .header("sec-fetch-site", "same-site")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty")
            .header(header::COOKIE, cookie_val)
            .send()
            .await
            .map_err(network_error)?;
        let status = response.status().as_u16();
        let set_cookies: Vec<String> = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok().map(str::to_owned))
            .collect();
        let env = read_json_bounded(&mut response, 2 * 1024 * 1024, "验证登录资料响应")
            .await
            .map_err(|mut e| {
                e.http_status = Some(status);
                e
            })?;
        if let Some(mut error) = envelope_error(status, &env) {
            error.http_status = Some(status);
            return Err(error);
        }
        if files::number(&env["code"], -1) != 0 || !env["data"].is_object() {
            return Err(Error::new("SERVER", "未能确认登录状态，请重试"));
        }
        if !set_cookies.is_empty() {
            session::merge_set_cookie(&mut candidate_doc, &set_cookies, "/1/clouddrive/config");
        }
        if session::cookie_header(&candidate_doc).is_empty() {
            return Err(Error::new("NEED_LOGIN", "登录信息已失效，请重新登录"));
        }
        let mut verified_uid = server_uid(&env);
        // Config often contains no user ID. Verify the candidate, never the
        // still-active session or an imported __uid value. Profile failure
        // leaves the verified drive login usable without inheriting a grant.
        if verified_uid.is_empty() {
            let endpoint = Url::parse(BROWSER_PROFILE_URL).unwrap();
            if let Some(header) = session::shared_login_header(&candidate_doc, &endpoint) {
                if let Ok(profile) = self
                    .read_browser_profile(generation, endpoint, header, Some(Duration::from_secs(5)))
                    .await
                {
                    verified_uid = server_uid(&profile);
                }
            }
        }
        self.ensure_session(generation)?;
        Ok(VerifiedLogin {
            generation,
            uid: verified_uid,
            cookies: candidate_doc["cookies"].take(),
        })
    }

    pub fn commit_login(&self, login: VerifiedLogin) -> Result<()> {
        let VerifiedLogin { generation, uid: verified_uid, cookies: candidate_cookies } = login;
        self.update_state(Some(generation), true, |doc| {
            let binding = if !verified_uid.is_empty() {
                reuse_or_mint_binding(doc, &verified_uid)
            } else {
                fresh_binding()
            };
            if doc["accountBinding"] != binding {
                doc["fastDownloadBinding"] = Value::Null;
            }
            doc["cookies"] = candidate_cookies;
            doc["expired"] = json!(false);
            doc["account"] = json!({ "userId": verified_uid });
            doc["accountBinding"] = json!(binding);
        })
    }
    #[cfg(test)]
    fn update_in_session(&self, generation: u64, change: impl FnOnce(&mut Value)) -> Result<()> {
        self.update_state(Some(generation), false, change)
    }
    fn update_in_session_if_changed(
        &self,
        generation: u64,
        change: impl FnOnce(&mut Value) -> bool,
    ) -> Result<bool> {
        let mut state = self.lock_state();
        if generation != state.session_generation {
            return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
        }
        let mut next = state.document.clone();
        if !change(&mut next) {
            return Ok(false);
        }
        next["savedAt"] = json!(session::now_ms());
        state.store.write(&next)?;
        state.document = next;
        Ok(true)
    }
    fn update_state(
        &self,
        expected: Option<u64>,
        replace_session: bool,
        change: impl FnOnce(&mut Value),
    ) -> Result<()> {
        let mut state = self.lock_state();
        if expected.is_some_and(|g| g != state.session_generation) {
            return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
        }
        let mut next = state.document.clone();
        change(&mut next);
        next["savedAt"] = json!(session::now_ms());
        state.store.write(&next)?;
        state.document = next;
        if replace_session {
            for grant in state.previews.drain(..) { grant.revoke(); }
            state.session_generation = state.session_generation.wrapping_add(1);
            state.member_requests = Default::default();
            state.active_qr = None;
            state.next_qr_flow_id = state.next_qr_flow_id.wrapping_add(1);
            state.active_coupon = None;
            state.secret_token = None;
        }
        Ok(())
    }
    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value> {
        self.get_in_session(self.session_generation(), path, query)
            .await
    }
    pub async fn post(&self, path: &str, body: Value) -> Result<Value> {
        self.post_in_session(self.session_generation(), path, body)
            .await
    }
    pub async fn get_in_session(
        &self,
        generation: u64,
        path: &str,
        query: &[(&str, String)],
    ) -> Result<Value> {
        self.request(generation, Method::GET, path, query, None)
            .await
    }
    pub async fn post_in_session(&self, generation: u64, path: &str, body: Value) -> Result<Value> {
        self.request(generation, Method::POST, path, &[], Some(body))
            .await
    }
    async fn member_info(&self, generation: u64, timeout: Option<Duration>) -> Result<Value> {
        self.share_member_request(generation, timeout.is_some(), || async move {
            let query = [
                ("fetch_subscribe", "true".into()),
                ("fetch_identity", "true".into()),
                ("_ch", "home".into()),
            ];
            self.get_metadata(generation, "/1/clouddrive/member", &query, timeout)
                .await
        })
        .await
    }

    async fn share_member_request<F: std::future::Future<Output = Result<Value>>>(
        &self,
        generation: u64,
        background: bool,
        fetch: impl FnOnce() -> F,
    ) -> Result<Value> {
        let request = {
            let mut state = self.lock_state();
            if state.session_generation != generation {
                return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
            }
            let slot = &mut state.member_requests[usize::from(background)];
            slot.upgrade().unwrap_or_else(|| {
                let request = Arc::new(MemberRequest::new());
                *slot = Arc::downgrade(&request);
                request
            })
        };
        // The weak reference only shares work between overlapping callers.
        let result = request.get_or_init(fetch).await;
        self.ensure_session(generation)?;
        result.clone()
    }

    fn metadata_timeout(&self, params: &Value) -> Option<Duration> {
        let seconds = params["background"]
            .as_bool()
            .filter(|background| *background)
            .and_then(|_| self.settings()["backgroundMetadataTimeoutSeconds"].as_u64())?;
        (seconds != 0).then(|| Duration::from_secs(seconds))
    }

    pub(crate) fn build_api_url(&self, path: &str, query: &[(&str, String)]) -> Result<Url> {
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut url = api_url(path, query)?;
        #[cfg(test)]
        if let Some(origin) = self.inner.api_origin_override.as_deref() {
            let base = Url::parse(origin).map_err(|_| Error::new("INVALID_ARG", "测试 API 地址无效"))?;
            url.set_scheme(base.scheme()).map_err(|_| Error::new("INVALID_ARG", "测试 API scheme 无效"))?;
            url.set_host(base.host_str()).map_err(|_| Error::new("INVALID_ARG", "测试 API host 无效"))?;
            url.set_port(base.port()).map_err(|_| Error::new("INVALID_ARG", "测试 API port 无效"))?;
        }
        Ok(url)
    }

    pub(crate) fn build_web_api_url(&self, path: &str, query: &[(&str, String)]) -> Result<Url> {
        #[cfg_attr(not(test), allow(unused_mut))]
        let mut url = api_url_for_origin(WEB_API_ORIGIN, path, query)?;
        #[cfg(test)]
        if let Some(origin) = self
            .inner
            .web_api_origin_override
            .as_deref()
            .or(self.inner.api_origin_override.as_deref())
        {
            let base = Url::parse(origin).map_err(|_| Error::new("INVALID_ARG", "测试 Web API 地址无效"))?;
            url.set_scheme(base.scheme()).map_err(|_| Error::new("INVALID_ARG", "测试 Web API scheme 无效"))?;
            url.set_host(base.host_str()).map_err(|_| Error::new("INVALID_ARG", "测试 Web API host 无效"))?;
            url.set_port(base.port()).map_err(|_| Error::new("INVALID_ARG", "测试 Web API port 无效"))?;
        }
        Ok(url)
    }

    async fn get_metadata(
        &self,
        generation: u64,
        path: &str,
        query: &[(&str, String)],
        timeout: Option<Duration>,
    ) -> Result<Value> {
        match timeout {
            Some(timeout) => {
                let url = self.build_api_url(path, query)?;
                self.get_metadata_url(generation, url, timeout).await
            }
            None => self.get_in_session(generation, path, query).await,
        }
    }

    async fn get_metadata_url(
        &self,
        generation: u64,
        url: Url,
        timeout: Duration,
    ) -> Result<Value> {
        let deadline = std::time::Instant::now() + timeout;
        for attempt in 0..2 {
            self.ensure_session(generation)?;
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(Error::new("TIMEOUT", "请求超时，请检查网络"));
            }
            let result = self
                .request_once(generation, Method::GET, url.clone(), None, remaining)
                .await;
            self.ensure_session(generation)?;
            let retryable = result.as_ref().err().is_some_and(|e| {
                matches!(e.code.as_str(), "NETWORK" | "SERVER")
                    && e.http_status.is_none_or(|s| s >= 500)
            });
            if attempt == 1 || !retryable {
                return result;
            }
            let backoff = Duration::from_millis(250);
            let after_err_remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if after_err_remaining <= backoff {
                return result;
            }
            tokio::time::sleep(backoff).await;
        }
        unreachable!()
    }

    async fn fetch_browser_account_endpoint(
        &self,
        generation: u64,
        url_str: &str,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let url = Url::parse(url_str).unwrap();
        let cookie = {
            let state = self.lock_state();
            if generation != state.session_generation {
                return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
            }
            session::cookie_header_for_url(&state.document, &url)
        };
        self.read_browser_profile(generation, url, cookie, timeout).await
    }

    async fn read_browser_profile(
        &self,
        generation: u64,
        url: Url,
        cookie: String,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        if cookie.is_empty() {
            return Ok(Value::Null);
        }
        let mut cookie = header::HeaderValue::from_str(&cookie)
            .map_err(|_| Error::new("INVALID_ARG", "账号 Cookie 格式无效"))?;
        cookie.set_sensitive(true);
        let mut response = self
            .inner
            .client
            .get(url)
            .header(header::COOKIE, cookie)
            .header(header::REFERER, "https://pan.quark.cn/")
            .header(header::ORIGIN, "https://pan.quark.cn")
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
            .timeout(timeout.unwrap_or(Duration::from_secs(20)))
            .send()
            .await
            .map_err(network_error)?;
        if !response.status().is_success() {
            return Err(Error::new("SERVER", "账号资料接口暂不可用"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network_error)? {
            if bytes.len() + chunk.len() > 65536 {
                return Err(Error::new("SERVER", "账号资料响应过大"));
            }
            bytes.extend_from_slice(&chunk);
        }
        self.ensure_session(generation)?;
        let env: Value =
            serde_json::from_slice(&bytes).map_err(|_| Error::new("SERVER", "账号资料格式无效"))?;
        if env["success"] != true {
            return Err(Error::new("SERVER", "账号资料尚未确认"));
        }
        Ok(
            if env["data"].as_object().is_some_and(|data| !data.is_empty()) {
                env
            } else {
                Value::Null
            },
        )
    }

    async fn browser_account_info(
        &self,
        generation: u64,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        let primary = self
            .fetch_browser_account_endpoint(
                generation,
                BROWSER_PROFILE_URL,
                timeout,
            )
            .await;
        match primary {
            Ok(env) if !env.is_null() => Ok(env),
            Err(e) if e.code == "ABORTED" => Err(e),
            first_result => {
                match self
                    .fetch_browser_account_endpoint(
                        generation,
                        "https://pan.quark.cn/account/info?fr=pc&platform=pc",
                        timeout,
                    )
                    .await
                {
                    Ok(env) if !env.is_null() => Ok(env),
                    Err(e) if e.code == "ABORTED" => Err(e),
                    _ => match first_result {
                        Ok(env) => Ok(env),
                        Err(e) => Err(e),
                    },
                }
            }
        }
    }

    pub(crate) async fn fetch_avatar(&self, url: Url, timeout: Duration) -> Option<String> {
        // The client has no cookie jar and does not follow redirects.
        let mut response = self
            .inner
            .client
            .get(url)
            .timeout(timeout)
            .send()
            .await
            .ok()?;
        if !response.status().is_success()
            || response
                .content_length()
                .is_some_and(|len| len > session::MAX_AVATAR_BYTES as u64)
        {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.ok()? {
            if bytes.len() + chunk.len() > session::MAX_AVATAR_BYTES {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        session::encode_avatar(&bytes)
    }
    async fn request(
        &self,
        generation: u64,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
    ) -> Result<Value> {
        self.request_with_headers(generation, method, path, query, body, &[])
            .await
    }

    pub(crate) async fn request_with_headers(
        &self,
        generation: u64,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
        extra_headers: &[(&str, &str)],
    ) -> Result<Value> {
        let url = self.build_api_url(path, query)?;
        self.ensure_session(generation)?;
        let tries = if method == Method::GET { 3 } else { 1 };
        for attempt in 0..tries {
            self.ensure_session(generation)?;
            let result = self
                .request_once_with(
                    generation,
                    method.clone(),
                    url.clone(),
                    body.as_ref().map(RequestBody::Json),
                    extra_headers,
                    Duration::from_secs(30),
                )
                .await;
            self.ensure_session(generation)?;
            if attempt + 1 == tries
                || result.as_ref().err().is_none_or(|e| {
                    !["NETWORK", "TIMEOUT", "SERVER", "RATE_LIMIT"].contains(&e.code.as_str())
                        || matches!(e.http_status, Some(400 | 413 | 422))
                })
            {
                return result;
            }
            tokio::time::sleep(Duration::from_millis(400 * (1u64 << (attempt * 2).min(4)))).await;
        }
        unreachable!()
    }

    pub(crate) async fn request_wg(
        &self,
        generation: u64,
        path: &str,
        query: &[(&str, String)],
        encoded_body: String,
        content_type: &str,
    ) -> Result<Value> {
        let url = self.build_api_url(path, query)?;
        self.ensure_session(generation)?;
        self.request_once_with(
            generation,
            Method::POST,
            url,
            Some(RequestBody::Raw(&encoded_body, content_type)),
            &[("X-U-Content-Encoding", "wg")],
            Duration::from_secs(30),
        )
        .await
    }

    async fn request_once(
        &self,
        generation: u64,
        method: Method,
        url: Url,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value> {
        self.request_once_with(
            generation,
            method,
            url,
            body.map(RequestBody::Json),
            &[],
            timeout,
        )
        .await
    }

    pub(crate) async fn request_web_with_headers(
        &self,
        generation: u64,
        method: Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<Value>,
        extra_headers: &[(&str, &str)],
    ) -> Result<Value> {
        let url = self.build_web_api_url(path, query)?;
        self.ensure_session(generation)?;
        self.request_once_with(
            generation,
            method,
            url,
            body.as_ref().map(RequestBody::Json),
            extra_headers,
            Duration::from_secs(30),
        )
        .await
    }

    async fn request_once_with(
        &self,
        generation: u64,
        method: Method,
        url: Url,
        body: Option<RequestBody<'_>>,
        extra_headers: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<Value> {
        let caller_has_secret = extra_headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(crate::vault::SECRET_AUTH_HEADER));
        let response_path = url.path().to_owned();
        let response_host = url
            .host_str()
            .map(str::to_ascii_lowercase)
            .filter(|h| h.ends_with(".quark.cn"))
            .unwrap_or_else(|| "drive-pc.quark.cn".to_owned());
        let (cookie, auto_secret) = {
            let state = self.lock_state();
            if state.session_generation != generation {
                return Err(Error::new("ABORTED", "账号已切换，请重新执行操作"));
            }
            let cookie = session::cookie_header_for_host_and_path(
                &state.document,
                &response_host,
                &response_path,
            );
            let secret = if !caller_has_secret && supports_auto_secret_auth(&response_path) {
                state
                    .secret_token
                    .as_ref()
                    .filter(|(g, tok)| *g == generation && !tok.is_empty())
                    .map(|(_, tok)| tok.clone())
            } else {
                None
            };
            (cookie, secret)
        };
        if cookie.is_empty() {
            return Err(Error::new("NEED_LOGIN", "请先登录夸克网盘"));
        }
        let secret_attached = caller_has_secret || auto_secret.is_some();
        let mut req = self
            .inner
            .client
            .request(method, url)
            .timeout(timeout)
            .header(header::REFERER, "https://pan.quark.cn/")
            .header(header::ORIGIN, "https://pan.quark.cn")
            .header(header::ACCEPT, "application/json, text/plain, */*")
            .header(header::ACCEPT_LANGUAGE, "zh-CN,zh;q=0.9,en;q=0.8")
            .header("sec-fetch-site", "same-site")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty");
        if !cookie.is_empty() {
            let mut sensitive = header::HeaderValue::from_str(&cookie)
                .map_err(|_| Error::new("INVALID_ARG", "登录资料包含无效 Cookie"))?;
            sensitive.set_sensitive(true);
            req = req.header(header::COOKIE, sensitive);
        }
        if let Some(tok) = auto_secret.as_deref() {
            if let Ok(mut hv) = header::HeaderValue::from_str(tok) {
                hv.set_sensitive(true);
                req = req.header(crate::vault::SECRET_AUTH_HEADER, hv);
            }
        }
        for &(name, val) in extra_headers {
            if let (Ok(hn), Ok(mut hv)) = (
                header::HeaderName::from_bytes(name.as_bytes()),
                header::HeaderValue::from_str(val),
            ) {
                if name.eq_ignore_ascii_case(crate::vault::SECRET_AUTH_HEADER) {
                    hv.set_sensitive(true);
                }
                req = req.header(hn, hv);
            }
        }
        let scoped_download = response_path == "/1/clouddrive/file/download"
            && matches!(body, Some(RequestBody::Json(b)) if b["token"].is_string());
        match body {
            Some(RequestBody::Json(v)) => {
                req = req.json(v);
            }
            Some(RequestBody::Raw(raw, ct)) => {
                req = req
                    .header(header::CONTENT_TYPE, ct)
                    .body(raw.to_owned());
            }
            None => {}
        }
        // POST is never automatically replayed: a timeout may follow a committed write.
        let mut response = req.send().await.map_err(network_error)?;
        let status = response.status().as_u16();
        let with_status = |mut error: Error| {
            error.http_status = Some(status);
            error
        };
        let set_cookies = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|h| h.to_str().ok().map(str::to_owned))
            .collect::<Vec<_>>();
        // A per-file grant is not a login check. Even HTTP 200 can carry a
        // refusal or malformed JSON and a Set-Cookie that clears the login.
        let merge_cookies = || {
            self.update_in_session_if_changed(generation, |doc| {
                session::merge_set_cookie_for_host(
                    doc,
                    &set_cookies,
                    &response_host,
                    &response_path,
                    false,
                )
            })
        };
        if !scoped_download && !set_cookies.is_empty() {
            merge_cookies()?;
        }
        const MAX_METADATA: usize = 8 * 1024 * 1024;
        if response
            .content_length()
            .is_some_and(|n| n > MAX_METADATA as u64)
        {
            return Err(with_status(Error::new("SERVER", "服务端元数据响应过大")));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|error| with_status(network_error(error)))? {
            if bytes.len().saturating_add(chunk.len()) > MAX_METADATA {
                return Err(with_status(Error::new("SERVER", "服务端元数据响应过大")));
            }
            bytes.extend_from_slice(&chunk);
        }
        self.ensure_session(generation)?;
        let env: Value = serde_json::from_slice(&bytes)
            .map_err(|_| with_status(Error::new("SERVER", "服务端未返回有效 JSON")))?;
        if let Some(mut error) = envelope_error(status, &env) {
            if error.biz_code == Some(24005) && secret_attached {
                self.clear_secret_token_in_session(generation);
            }
            if error.code == "NEED_LOGIN" && scoped_download {
                error.code = "FORBIDDEN".into();
                error.message = "本次下载凭证不可用".into();
            } else if error.code == "NEED_LOGIN" {
                let _ = self.update_in_session_if_changed(generation, |doc| {
                    if doc["expired"] == true {
                        false
                    } else {
                        doc["expired"] = json!(true);
                        true
                    }
                });
            }
            return Err(error);
        }
        if scoped_download && !set_cookies.is_empty() {
            merge_cookies()?;
        }
        Ok(env)
    }
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        Box::pin(self.call_inner(method, params)).await
    }

    async fn call_inner(&self, method: &str, params: Value) -> Result<Value> {
        match method {
            "preview.open" => self.preview_open(params).await,
            "preview.close" => self.preview_close(params),
            "auth.status" => Ok(self.call_status()),
            "auth.qrStart" => self.qr_start().await,
            "auth.qrPoll" => self.qr_poll(&params).await,
            "auth.qrCancel" => Ok(self.qr_cancel(&params)),
            "auth.keepalive" => self.flush_session_keepalive().await,
            "coupon.check" => self.coupon_check(&params).await,
            "coupon.consume" => self.coupon_consume(&params).await,
            "auth.verify" => {
                let generation = self.session_generation();
                let state = self.call_status();
                if self.cookie_header().is_empty()
                    || (state["expired"] == true && params["force"] != true)
                {
                    return Ok(state);
                }
                match self
                    .get_in_session(generation, "/1/clouddrive/config", &[])
                    .await
                {
                    Ok(_) => {
                        self.update_in_session_if_changed(generation, |doc| {
                            let mut dirty = false;
                            if doc["expired"] != false {
                                doc["expired"] = json!(false);
                                dirty = true;
                            }
                            if doc["accountBinding"].as_str().is_none_or(str::is_empty) {
                                doc["accountBinding"] = json!(fresh_binding());
                                dirty = true;
                            }
                            dirty
                        })?;
                        Ok(self.call_status())
                    }
                    Err(e) if e.code == "NEED_LOGIN" => Ok(self.call_status()),
                    Err(e) => Err(e),
                }
            }
            "auth.logout" => {
                self.update_state(None, true, |doc| {
                    doc["cookies"] = json!([]);
                    doc["expired"] = json!(false);
                    doc["account"] = Value::Null;
                    doc["accountBinding"] = Value::Null;
                    doc["fastDownloadBinding"] = Value::Null;
                })?;
                Ok(Value::Null)
            }
            "auth.quota" => {
                let generation = self.request_generation(&params)?;
                if params["dlFlow"] == true {
                    let env = self
                        .get_in_session(generation, "/1/clouddrive/quota/remain", &[("type", "DL_FLOW".into())])
                        .await?;
                    let flow = env["data"].get("DL_FLOW").unwrap_or(&env["data"]);
                    return Ok(
                        json!({"total":files::number(&flow["total"], -1),"used":files::number(&flow["used"], -1),"free":files::number(&flow["remain"], -1)}),
                    );
                }
                let env = self.member_info(generation, self.metadata_timeout(&params)).await?;
                if let Some(tier) = session::classify_member_tier(&env) {
                    let _ = self.update_in_session_if_changed(generation, |doc| {
                        if !doc["account"].is_object() {
                            doc["account"] = json!({});
                        }
                        if doc["account"]["memberTier"].as_str() == Some(tier) {
                            return false;
                        }
                        doc["account"]["memberTier"] = json!(tier);
                        true
                    });
                }
                Ok(parse_member_quota(&env))
            }
            "auth.getUserInfo" => self.user_info(&params).await,
            "settings.get" => Ok(self.settings()),
            "settings.set" => self.set_settings(params),
            _ if method.starts_with("archive.") => self
                .run_feature(Feature::Archive, self.files_call(method, params))
                .await,
            "fs.library" => self.library(params).await,
            "fs.category" => self.run_feature(Feature::Categories, self.files_call(method,params)).await,
            _ if method.starts_with("fs.") || method.starts_with("recycle.") => {
                self.files_call(method, params).await
            }
            _ if method.starts_with("share.") => self
                .run_feature(Feature::Share, self.share_call(method, params))
                .await,
            _ if method.starts_with("secret.") => self.secret_call(method, params).await,
            _ if method.starts_with("offline.") => self.offline_call(method, params).await,
            _ => Err(Error::new("INVALID_ARG", "未知核心方法")),
        }
    }
    async fn user_info(&self, params: &Value) -> Result<Value> {
        let generation = self.request_generation(params)?;
        let timeout = self.metadata_timeout(params);
        let started = std::time::Instant::now();
        let avatar_budget = || {
            let max = Duration::from_secs(5);
            timeout.map_or(max, |t| t.saturating_sub(started.elapsed()).min(max))
        };
        let cached = self.lock_state().document["account"].clone();
        let browser_profile = async {
            let env = self.browser_account_info(generation, timeout).await?;
            let mut profile = json!({});
            session::merge_user_info(&mut profile, &env);
            let avatar_value = &profile["avatar"];
            let has_avatar = session::inline_avatar(avatar_value).is_some()
                || session::avatar_url(avatar_value).is_some();
            let image = if has_avatar {
                self.ensure_session(generation)?;
                self.profile_avatar(avatar_value, &cached, avatar_budget())
                    .await
            } else {
                None
            };
            Ok::<_, Error>((!env.is_null(), profile, has_avatar, image))
        };
        let (member, config, browser) = tokio::join!(
            self.member_info(generation, timeout),
            self.get_metadata(generation, "/1/clouddrive/config", &[], timeout),
            browser_profile,
        );
        let mut info =
            json!({"nickname":"","avatar":"","memberLabel":"","memberTier":"UNKNOWN","userId":""});
        let mut received = false;
        let mut last_error = None;
        for result in [member, config] {
            match result {
                Ok(env) => {
                    received = true;
                    session::merge_user_info(&mut info, &env);
                }
                Err(e) if matches!(e.code.as_str(), "NEED_LOGIN" | "ABORTED") => return Err(e),
                Err(e) => last_error = Some(e),
            }
        }
        let mut from_browser = false;
        let mut image = None;
        match browser {
            Ok((available, profile, has_avatar, browser_image)) => {
                received |= available;
                from_browser = has_avatar;
                image = browser_image;
                if let Some(name) = profile.get("nickname") {
                    info["nickname"] = name.clone();
                }
                if info["userId"] == "" {
                    if let Some(id) = profile.get("userId") {
                        info["userId"] = id.clone();
                    }
                }
            }
            Err(e) if e.code == "ABORTED" => return Err(e),
            Err(e) if last_error.is_none() => last_error = Some(e),
            Err(_) => {}
        }
        if !received {
            return Err(last_error.unwrap_or_else(|| Error::new("SERVER", "无法读取账号资料")));
        }
        if !from_browser {
            self.ensure_session(generation)?;
            image = self
                .profile_avatar(&info["avatar"], &cached, avatar_budget())
                .await;
        }
        self.update_in_session_if_changed(generation, |doc| {
            let cached = &doc["account"];
            session::merge_cached_user_info(&mut info, cached);
            let (avatar, source) = image.unwrap_or_else(|| {
                let avatar = session::inline_avatar(&cached["avatar"])
                    .unwrap_or("")
                    .to_owned();
                let source = session::avatar_url(&cached["avatarSource"])
                    .or_else(|| session::avatar_url(&cached["avatar"]))
                    .map(|url| url.to_string());
                (avatar, source)
            });
            info["avatar"] = json!(avatar);
            info["memberLabel"] = json!(session::member_label(&info));
            let mut account = info.clone();
            if let Some(source) = source {
                account["avatarSource"] = json!(source);
            }
            if doc["account"] == account {
                return false;
            }
            doc["account"] = account;
            if let Some(uid) = info["userId"].as_str().filter(|s| !s.is_empty()) {
                record_user_binding_if_present(doc, uid);
            }
            true
        })?;
        self.ensure_session(generation)?;
        info["sessionGeneration"] = json!(generation);
        Ok(info)
    }

    async fn profile_avatar(
        &self,
        avatar: &Value,
        cached: &Value,
        budget: Duration,
    ) -> Option<(String, Option<String>)> {
        if let Some(inline) = session::inline_avatar(avatar) {
            return Some((inline.to_owned(), None));
        }
        let url = session::avatar_url(avatar)
            .or_else(|| session::avatar_url(&cached["avatarSource"]))
            .or_else(|| session::avatar_url(&cached["avatar"]))?;
        let source = url.to_string();
        if budget.is_zero()
            || (cached["avatarSource"].as_str() == Some(source.as_str())
                && session::inline_avatar(&cached["avatar"]).is_some())
        {
            return None;
        }
        self.fetch_avatar(url, budget)
            .await
            .map(|image| (image, Some(source)))
    }

    pub(crate) fn call_status(&self) -> Value {
        let state = self.lock_state();
        let mut status = session::account_state(&state.document);
        status["fastSelected"] = json!(session::fast_selected(&state.document));
        status["sessionGeneration"] = json!(state.session_generation);
        status
    }

    async fn coupon_check(&self, params: &Value) -> Result<Value> {
        let generation = self.request_generation(params)?;
        let tier = self.member_tier();
        if tier != "NORMAL" && tier != "UNKNOWN" {
            return Ok(json!({
                "available": false,
                "effective": false,
                "status": "ALREADY_VIP",
                "durationSec": 0,
            }));
        }
        let env = self
            .post_in_session(generation, "/1/clouddrive/dl_accel_coupon/qualification", json!({}))
            .await;
        match env {
            Ok(v) => {
                let d = &v["data"];
                let status = d["qualification_status"]
                    .as_str()
                    .unwrap_or("UNQUALIFIED")
                    .to_ascii_uppercase();
                let coupon = &d["coupon"];
                let product_id = coupon["product_id"].as_str().unwrap_or("").trim();
                let duration_sec = files::number(&coupon["product_last"], 30).max(0);
                let expired_left_ms = files::number(&coupon["expired_left"], 0).max(0);
                let remaining_sec = expired_left_ms / 1000;
                let accel_ratio = parse_coupon_ratio(&d["accel_ratio"]);
                let available = status == "QUALIFIED" && !product_id.is_empty();
                let effective = status == "EFFECTIVE";
                if effective && expired_left_ms > 0 {
                    let mut state = self.lock_state();
                    if state.session_generation != generation { return Err(Error::new("ABORTED", "账号已切换")); }
                    let expires_at = session::now_ms().saturating_add(expired_left_ms);
                    let existing_task = state
                        .active_coupon
                        .as_ref()
                        .and_then(|c| c.task_id.clone());
                    state.active_coupon = Some(ActiveCoupon {
                        accel_ratio: if accel_ratio > 0.0 { accel_ratio } else { 2.0 },
                        expires_at_ms: expires_at,
                        task_id: existing_task,
                    });
                }
                Ok(json!({
                    "available": available,
                    "effective": effective,
                    "status": status,
                    "productId": product_id,
                    "durationSec": if available || effective { duration_sec } else { 0 },
                    "remainingSec": if effective { remaining_sec } else { 0 },
                    "accelRatio": accel_ratio,
                }))
            }
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "COUPON_UNQUALIFIED" | "COUPON_EXPIRED" | "NOT_FOUND" | "FORBIDDEN"
                ) =>
            {
                Ok(json!({
                    "available": false,
                    "effective": false,
                    "status": "UNQUALIFIED",
                    "durationSec": 0,
                }))
            }
            Err(e) => Err(e),
        }
    }

    async fn coupon_consume(&self, params: &Value) -> Result<Value> {
        let generation = self.request_generation(params)?;
        let product_id = params["productId"]
            .as_str()
            .or_else(|| params["product_id"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .ok_or_else(|| Error::new("INVALID_ARG", "缺少有效的加速体验券编号"))?;
        let duration_sec = params["durationSec"]
            .as_i64()
            .or_else(|| params["product_last"].as_i64())
            .filter(|&v| v > 0 && v <= 3600)
            .unwrap_or(30);
        let task_id = params["taskId"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned);
        let env = self
            .post_in_session(
                generation,
                "/1/clouddrive/dl_accel_coupon/consume",
                json!({
                    "product_id": product_id,
                    "product_last": duration_sec,
                }),
            )
            .await?;
        let d = &env["data"];
        let now = session::now_ms();
        let raw_ratio = parse_coupon_ratio(&d["accel_ratio"]);
        let accel_ratio = if raw_ratio > 0.0 { raw_ratio } else { 1.0 };
        let explicit_expired_at = d.get("expired_at").and_then(|v| {
            let raw = v
                .as_f64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))?;
            if !raw.is_finite() || raw <= 0.0 {
                return None;
            }
            let ms = if raw < 1e11 {
                (raw * 1000.0).round() as i64
            } else {
                raw.round() as i64
            };
            (ms > now).then_some(ms)
        });
        let explicit_left_ms = d
            .get("expired_left")
            .map(|v| files::number(v, 0))
            .filter(|&ms| ms > 0);
        let (expires_at_ms, actual_duration) = if let Some(exp_ms) = explicit_expired_at {
            let secs = exp_ms.saturating_sub(now).saturating_add(999) / 1000;
            (exp_ms, secs.clamp(1, 3600))
        } else if let Some(left_ms) = explicit_left_ms {
            let secs = left_ms.saturating_add(999) / 1000;
            (now.saturating_add(left_ms), secs.clamp(1, 3600))
        } else {
            let secs = files::number(
                d.get("duration")
                    .or_else(|| d.get("product_last"))
                    .unwrap_or(&Value::Null),
                duration_sec,
            )
            .clamp(1, 3600);
            (now.saturating_add(secs * 1000), secs)
        };
        {
            let mut state = self.lock_state();
            if state.session_generation != generation {
                return Err(Error::new("ABORTED", "账号已切换"));
            }
            state.active_coupon = Some(ActiveCoupon {
                accel_ratio,
                expires_at_ms,
                task_id: task_id.clone(),
            });
        }
        Ok(json!({
            "consumed": true,
            "effective": true,
            "durationSec": actual_duration,
            "expiresAtMs": expires_at_ms,
            "accelRatio": accel_ratio,
            "taskId": task_id,
        }))
    }
}

pub(crate) async fn read_json_bounded(
    response: &mut reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Value> {
    if response
        .content_length()
        .is_some_and(|n| n > max_bytes as u64)
    {
        return Err(Error::new("SERVER", format!("{label}过大")));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(network_error)? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(Error::new("SERVER", format!("{label}过大")));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| Error::new("SERVER", format!("{label}格式无效")))
}

fn parse_coupon_ratio(v: &Value) -> f64 {
    let raw = v
        .as_f64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok()))
        .unwrap_or(0.0);
    if raw.is_finite() && raw > 0.0 {
        (raw * 100.0).round() / 100.0
    } else {
        0.0
    }
}

pub(crate) fn server_uid(env: &Value) -> String {
    for container in [
        &env["data"],
        &env["data"]["user_info"],
        &env["data"]["userInfo"],
        &env["data"]["member_info"],
        &env["data"]["member"],
        env,
    ] {
        for k in ["uid", "ucid", "userId", "user_id", "originUid"] {
            if let Some(id) = container[k]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "0" && s.len() <= 256)
                .map(str::to_owned)
                .or_else(|| container[k].as_u64().filter(|n| *n > 0).map(|n| n.to_string()))
            {
                return id;
            }
        }
    }
    String::new()
}

pub(crate) fn reuse_or_mint_binding(doc: &mut Value, uid: &str) -> String {
    if !doc["userBindings"].is_object() {
        doc["userBindings"] = json!({});
    }
    if let Some(existing) = doc["userBindings"][uid]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
    {
        return existing.to_owned();
    }
    let binding = fresh_binding();
    if let Some(map) = doc["userBindings"].as_object_mut() {
        if map.len() >= 16 {
            if let Some(first_key) = map.keys().next().cloned() {
                map.remove(&first_key);
            }
        }
        map.insert(uid.to_owned(), json!(binding));
    }
    binding
}

fn record_user_binding_if_present(doc: &mut Value, uid: &str) {
    let Some(binding) = doc["accountBinding"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(str::to_owned)
    else {
        return;
    };
    if !doc["userBindings"].is_object() {
        doc["userBindings"] = json!({});
    }
    if let Some(map) = doc["userBindings"].as_object_mut() {
        if !map.contains_key(uid) {
            if map.len() >= 16 {
                if let Some(first_key) = map.keys().next().cloned() {
                    map.remove(&first_key);
                }
            }
            map.insert(uid.to_owned(), json!(binding));
        }
    }
}

fn parse_member_quota(env: &Value) -> Value {
    let data = &env["data"];
    let pick = |keys: &[&str]| -> i64 {
        for container in [data, &data["member_info"], &data["quota"], env] {
            if let Some(obj) = container.as_object() {
                for &k in keys {
                    if let Some(v) = obj.get(k) {
                        let n = files::number(v, -1);
                        if n >= 0 {
                            return n;
                        }
                    }
                }
            }
        }
        -1
    };
    let total = pick(&["total_capacity", "total", "capacity", "space_total"]);
    let used = pick(&["use_capacity", "used_capacity", "used", "space_used"]);
    let explicit_free = pick(&["free_capacity", "remain_capacity", "free", "remain"]);
    let free = if total >= 0 && used >= 0 {
        (total - used).max(0)
    } else if explicit_free >= 0 {
        explicit_free
    } else {
        -1
    };
    json!({"total": total, "used": used, "free": free})
}

pub(crate) fn supports_auto_secret_auth(path: &str) -> bool {
    matches!(
        path,
        "/1/clouddrive/file/download"
            | "/1/clouddrive/file/info"
            | "/1/clouddrive/dir/detail"
            | "/1/clouddrive/file"
            | "/1/clouddrive/file/rename"
            | "/1/clouddrive/file/move"
            | "/1/clouddrive/file/copy"
            | "/1/clouddrive/file/delete"
            | "/1/clouddrive/archive/target_dir"
            | "/1/clouddrive/archive/preview_tree"
            | "/1/clouddrive/archive/unarchive"
    )
}

pub(crate) fn api_url(path: &str, query: &[(&str, String)]) -> Result<Url> {
    api_url_for_origin(API_ORIGIN, path, query)
}

pub(crate) fn api_url_for_origin(
    origin: &str,
    path: &str,
    query: &[(&str, String)],
) -> Result<Url> {
    if origin != API_ORIGIN && origin != WEB_API_ORIGIN {
        return Err(Error::new("FORBIDDEN", "禁止向非夸克 API 地址发送登录资料"));
    }
    let base = Url::parse(origin).unwrap();
    let mut url = base
        .join(path)
        .map_err(|_| Error::new("INVALID_ARG", "API 路径无效"))?;
    let allowed_path = if origin == WEB_API_ORIGIN {
        url.path() == "/1/clouddrive/file/v2/play"
    } else {
        url.path().starts_with("/1/clouddrive/")
            || url.path() == "/2/clouddrive/file/advanced_sort"
    };
    if url.origin() != base.origin()
        || !allowed_path
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.query().is_some()
    {
        return Err(Error::new("FORBIDDEN", "禁止向非夸克 API 地址发送登录资料"));
    }
    {
        let mut pairs = url.query_pairs_mut();
        pairs
            .append_pair("pr", "ucpro")
            .append_pair("fr", "pc")
            .append_pair("uc_param_str", UC_PARAMS)
            .append_pair("device_model", &device_model());
        for (key, value) in query {
            if !["pr", "fr", "uc_param_str", "device_model"].contains(key) {
                pairs.append_pair(key, value);
            }
        }
    }
    Ok(url)
}
pub(crate) fn network_error(e: reqwest::Error) -> Error {
    // reqwest::Error may include signed URLs; never propagate its Display string.
    if e.is_timeout() {
        Error::new("TIMEOUT", "请求超时，请检查网络")
    } else {
        Error::new("NETWORK", "网络请求失败，请检查网络连接和代理")
    }
}
pub(crate) fn envelope_error(http_status: u16, env: &Value) -> Option<Error> {
    if !env.is_object() {
        return Some(Error::new("SERVER", "服务端未返回有效 API 包络"));
    }
    let biz = if env["code"].is_null() {
        0
    } else {
        files::number(&env["code"], i64::MIN)
    };
    let status = if env["status"].is_null() {
        http_status as i64
    } else {
        files::number(&env["status"], i64::MIN)
    };
    if (200..300).contains(&http_status) && (200..300).contains(&status) && biz == 0 {
        return None;
    }
    let message = env["message"].as_str().unwrap_or("");
    let capacity = biz == 32003
        && (message.to_ascii_lowercase().contains("capacity")
            || !env["metadata"]["missing_capacity"].is_null());
    let (code, fallback) = if capacity {
        ("NO_SPACE", "网盘容量不足")
    } else if biz == 27001 {
        ("ARCHIVE_NEED_PWD", "该压缩包已加密，请输入解压密码")
    } else if biz == 27002 {
        ("ARCHIVE_PWD_ERROR", "解压密码不正确，请重新输入")
    } else if biz == 23008 {
        ("CONFLICT", "目标位置已存在同名文件或目录")
    } else if biz == 26101 {
        ("ARCHIVE_DAMAGED", "压缩包已损坏或无法读取")
    } else if biz == 26102 || biz == 26106 || biz == 32030 {
        ("ARCHIVE_TOO_LARGE", "压缩包或解压后体积超出云解压限制")
    } else if biz == 26103 {
        ("ARCHIVE_UNSUPPORTED", "暂不支持云解压该压缩包格式")
    } else if biz == 26104 {
        ("ARCHIVE_TOO_MANY_FILES", "压缩包内文件数量过多，超出云端预览或解压限制")
    } else if biz == 26105 {
        ("SERVER", "云解压服务繁忙，请稍后重试")
    } else if biz == 32019 {
        ("RATE_LIMIT", "同时进行的云解压任务数已达上限，请稍后再试")
    } else if biz == 32020 {
        ("FORBIDDEN", "当前账号免费云解压次数已用完（需会员权益）")
    } else if biz == 41006 || biz == 41009 {
        ("SHARE_NOT_FOUND", "分享链接不存在或已被删除")
    } else if biz == 41007 {
        ("SHARE_BAD_PASSCODE", "提取码不正确，请重新输入")
    } else if biz == 41008 {
        ("SHARE_NEED_PASSCODE", "该分享已加密，请输入提取码")
    } else if biz == 41010 || biz == 41026 || biz == 41028 {
        ("SHARE_ILLEGAL", "该分享内容违规，无法访问")
    } else if biz == 41011 || biz == 41012 || biz == 41019 {
        ("SHARE_EXPIRED", "分享链接已失效或被取消")
    } else if biz == 41016 {
        ("SHARE_STOKEN_EXPIRED", "分享访问凭证已过期，请重新解析")
    } else if biz == 41022 || biz == 41023 {
        ("SHARE_AUDITING", "该分享正在审核中，请稍后再试")
    } else if biz == 41029 || biz == 41030 || biz == 41031 {
        ("SHARE_FORBIDDEN", "当前分享受限，无法访问或保存")
    } else if biz == 45058 {
        ("SHARE_READER_LIMIT", "该私密分享已达访问人数上限")
    } else if biz == 41060 {
        (
            "SHARE_DIRECT_FORBIDDEN",
            "该分享不支持免转存直接下载，请先保存到网盘后再下载",
        )
    } else if biz == 43004 {
        ("INVALID_ARG", "本地系统时间偏差较大，请校准系统时间后重试")
    } else if matches!(biz, 43001 | 43006 | 43008) {
        ("SERVER", "上传任务状态异常，请重试")
    } else if biz == 43005 {
        ("CONFLICT", "上传过程中本地文件已变化，请勿修改后重试")
    } else if biz == 21002 {
        ("VIDEO_TRANSCODING", "视频正在云端转码中，请稍后重试或切换清晰度")
    } else if biz == 21005 {
        ("NOT_FOUND", "视频或媒体资源不存在")
    } else if biz == 33303 || biz == 33310 || biz == 33401 {
        ("COUPON_UNQUALIFIED", "当前账号暂无可用的加速体验券")
    } else if biz == 33403 || biz == 33404 {
        ("COUPON_EXPIRED", "加速体验券已失效或已用完")
    } else if biz == 35002 {
        (
            "SECRET_NOT_SET",
            "当前账号尚未设置隐私空间密码，请先在夸克网盘开启隐私空间",
        )
    } else if biz == 35004 {
        ("RATE_LIMIT", "隐私空间密码输错次数过多，请 5 分钟后再试")
    } else if matches!(
        biz,
        14002 | 14003 | 14005 | 14007 | 14008 | 14009 | 14010 | 23001 | 23005 | 23010
    ) {
        ("SERVER", "服务暂时繁忙，请稍后重试")
    } else if matches!(biz, 14004 | 14006 | 14013 | 23004 | 25008 | 25014) {
        ("NOT_FOUND", "云端文件或任务不存在")
    } else if matches!(biz, 14012 | 14016 | 25005) {
        ("INVALID_ARG", "文件名或请求参数格式无效")
    } else if biz == 14014 {
        ("FORBIDDEN", "文字信息涉及违规")
    } else if biz == 24005 {
        ("SECRET_LOCKED", "隐私空间已锁定或文件受保护，请解锁后重试")
    } else if biz == 23018 {
        ("FORBIDDEN", "该文件暂不支持下载")
    } else if biz == 23006 {
        ("CONFLICT", "文件或文件夹状态已更新，请刷新重试")
    } else if matches!(biz, 23002 | 23003 | 23014 | 23015 | 23029..=23032 | 32007) {
        ("CONFLICT", "目标文件或目录存在冲突，请刷新后重试")
    } else if matches!(biz, 23017 | 38001) {
        ("FORBIDDEN", "该文件或目录当前无法操作")
    } else if biz == 25003 || biz == 25004 || biz == 32004 {
        ("NO_SPACE", "网盘容量不足或文件大小超出限制")
    } else if matches!(biz, 26003..=26013) {
        ("INVALID_ARG", "该文档暂不支持转换或超出限制")
    } else if biz == 27003 {
        ("FORBIDDEN", "文档受保护或密码错误，无法转换")
    } else if biz == 28001 || biz == 32005 {
        ("FORBIDDEN", "已超出账号操作次数限制")
    } else if matches!(biz, 32009 | 32010) {
        ("FORBIDDEN", "登录设备数量已达上限或设备受限")
    } else if biz == 32011 {
        ("FORBIDDEN", "需要进行安全验证后才能继续操作")
    } else if biz == 23027 || biz == 23035 || biz == 23039 {
        ("FORBIDDEN", "该文件受系统保护或状态异常，无法操作")
    } else if biz == 31001 || biz == 31003 || biz == 31004 || http_status == 401 || status == 401 {
        ("NEED_LOGIN", "登录状态已失效，请重新登录")
    } else if biz == 31005 || biz == 31006 || biz == 31007 {
        ("RATE_LIMIT", "账号触发安全风控校验，请稍后再试")
    } else if matches!(
        biz,
        32001 | 32002 | 32006 | 32016..=32018 | 32022
    ) {
        ("QUOTA_EXCEEDED", "超出单次操作数量或容量限制")
    } else if matches!(biz, 41001..=41005) {
        ("SHARE_INVALID", "分享参数无效或链接格式不正确")
    } else if matches!(biz, 41017 | 41018) {
        ("SHARE_EXPIRED", "分享链接已过期或失效")
    } else if biz == 41020 {
        (
            "SHARE_FORBIDDEN",
            "该分享暂不支持免转存直接下载，建议先保存到网盘后再下载",
        )
    } else if matches!(
        biz,
        41013..=41015 | 41024 | 41025 | 41033 | 41035 | 41038 | 41049..=41051
    ) {
        ("SHARE_FORBIDDEN", "该分享暂不可转存或下载")
    } else if biz == 22001 {
        ("FORBIDDEN", "该文件包含违规信息，无法下载或访问")
    } else if biz == 31002 || http_status == 403 || status == 403 {
        ("FORBIDDEN", "没有权限执行该操作")
    } else if biz == 21001 || http_status == 404 || status == 404 {
        ("NOT_FOUND", "资源不存在")
    } else if http_status == 412 || status == 412 || http_status == 429 || status == 429 {
        ("RATE_LIMIT", "请求过于频繁，请稍后再试")
    } else if http_status == 409 || status == 409 {
        ("CONFLICT", "目标位置已存在同名文件或目录")
    } else if biz == 14001 || http_status == 400 || status == 400 {
        ("INVALID_ARG", "请求参数有误")
    } else if biz == 500 || http_status >= 500 || status >= 500 {
        ("SERVER", "服务端暂时不可用，请稍后重试")
    } else {
        ("UNKNOWN", "操作失败，请重试")
    };
    // Remote messages can contain signed URLs or reflected credentials. Expose
    // stable, local error text; protocol codes retain the useful diagnostics.
    let mut error = Error::new(code, fallback);
    error.biz_code = (biz != i64::MIN).then_some(biz);
    error.http_status = Some(http_status);
    Some(error)
}
pub(crate) fn sanitize_device_model(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len().min(20));
    let mut paren_depth: usize = 0;
    let mut bracket_depth: usize = 0;
    let mut prev_space = true;
    for ch in raw.chars() {
        match ch {
            '(' => paren_depth = paren_depth.saturating_add(1),
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '[' => bracket_depth = bracket_depth.saturating_add(1),
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            _ if paren_depth > 0 || bracket_depth > 0 => {}
            c if c.is_whitespace() => {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            }
            c => {
                out.push(c);
                prev_space = false;
            }
        }
    }
    out.trim()
        .chars()
        .take(20)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

pub fn device_model() -> String {
    static MODEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    MODEL
        .get_or_init(|| {
            #[cfg(target_os = "macos")]
            let raw = "Mac";
            #[cfg(target_os = "windows")]
            let raw = if cfg!(target_pointer_width = "64") {
                "Windows 10 x64"
            } else {
                "Windows 10 x86"
            };
            #[cfg(target_os = "android")]
            let raw = "Android";
            #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "android")))]
            let raw = match std::env::consts::ARCH {
                "aarch64" => "Linux arm64",
                "x86_64" => "Linux x64",
                _ => "Linux",
            };
            sanitize_device_model(raw)
        })
        .clone()
}


pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(data))
}

#[cfg(test)]
mod tests;
