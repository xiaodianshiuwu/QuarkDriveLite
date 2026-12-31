//! In-process, revocable byte-range access to the signed-in user's own files.
//! Only a random handle leaves Rust. No disk cache, listening socket or transfer job.
use super::{features::Feature, Core, Error, Result};
use reqwest::{header, Url};
use serde_json::{json, Value};
use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Semaphore;

const SEGMENT: u64 = 2 * 1024 * 1024;
const TEXT: u64 = 256 * 1024;
const IMAGE: u64 = 16 * 1024 * 1024;
const IDLE: Duration = Duration::from_secs(30 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RefreshKind {
    Download,
    PlayDirect { quality: String },
}

pub(crate) struct Grant {
    token: String,
    generation: u64,
    fid: String,
    url: Mutex<Url>,
    mime: &'static str,
    size: u64,
    pub(super) feature: Feature,
    pub(super) secret: bool,
    refresh: RefreshKind,
    playlist: Option<Playlist>,
    touched: Mutex<Instant>,
    slots: Semaphore,
    active: super::features::Activity,
}

impl Grant {
    // Other in-flight segments hold an Arc while a video is playing. They must
    // not prevent this access from renewing the inactivity deadline.
    fn active_at(&self, renew: bool) -> bool {
        let mut touched = self.touched.lock().unwrap_or_else(|e| e.into_inner());
        if touched.elapsed() >= IDLE {
            return false;
        }
        if renew {
            *touched = Instant::now();
        }
        true
    }
    pub(super) fn revoke(&self) {
        self.active.cancel();
    }
}
fn bad() -> Error {
    Error::new("PREVIEW", "文件暂时无法预览，请尝试下载原文件")
}
fn gone() -> Error {
    Error::new("ABORTED", "预览已关闭，请重新打开")
}
fn format(name: &str) -> Option<(Feature, &'static str)> {
    let mime = match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "pdf" | "doc" | "docx" | "ppt" | "pptx" | "xls" | "xlsx" => "application/x-quark-pages",
        "mp4" | "m4v" | "avi" | "flv" | "ts" | "wmv" | "rmvb" | "3gp" | "m2ts" | "mpg"
        | "mpeg" => "video/mp4",
        "mov" => "video/quicktime",
        "webm" => "video/webm",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "wav" => "audio/wav",
        "flac" => "audio/flac",
        "aac" => "audio/aac",
        "ogg" | "oga" => "audio/ogg",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "avif" => "image/avif",
        "txt" | "log" | "md" | "json" | "csv" | "srt" | "vtt" | "lrc" => "text/plain",
        _ => return None,
    };
    Some((
        if mime.starts_with("image/") {
            Feature::Images
        } else if mime == "application/x-quark-pages" {
            Feature::Documents
        } else if mime == "text/plain" {
            Feature::Text
        } else {
            Feature::Media
        },
        mime,
    ))
}

fn is_native_video(name: &str) -> bool {
    matches!(
        name.rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .as_deref(),
        Some("mp4" | "m4v" | "mov" | "webm")
    )
}

fn parse_positive_u64(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str()?.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
}

fn is_subtitle(name: &str) -> bool {
    matches!(
        name.rsplit_once('.')
            .map(|(_, v)| v.to_ascii_lowercase())
            .as_deref(),
        Some("srt" | "vtt")
    )
}

fn page_type(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if b.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else {
        None
    }
}

fn validated_url(raw: &str) -> Result<Url> {
    let mut url = Url::parse(raw).map_err(|_| bad())?;
    let host = url.host_str().ok_or_else(bad)?.to_ascii_lowercase();
    let allowed_host = [
        ".quark.cn",
        ".uc.cn",
        ".aliyuncs.com",
        ".alicdn.com",
        ".alikunlun.com",
    ]
    .iter()
    .any(|suffix| host.ends_with(suffix));
    if !allowed_host
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return Err(bad());
    }
    match url.scheme() {
        "https" => Ok(url),
        "http" => {
            url.set_scheme("https").map_err(|_| bad())?;
            Ok(url)
        }
        _ => Err(bad()),
    }
}

fn range(header: Option<&str>, size: u64, cap: u64) -> Option<(u64, u64)> {
    let last = size.checked_sub(1)?;
    let (start, end) = match header {
        None => (0, last),
        Some(s) => {
            let (a, b) = s.trim().strip_prefix("bytes=")?.split_once('-')?;
            if a.is_empty() {
                let n = b.parse::<u64>().ok()?;
                if n == 0 {
                    return None;
                }
                (size.saturating_sub(n.min(cap)), last)
            } else {
                (
                    a.parse::<u64>().ok()?,
                    if b.is_empty() {
                        last
                    } else {
                        last.min(b.parse::<u64>().ok()?)
                    },
                )
            }
        }
    };
    (start <= end).then_some((start, end.min(start.saturating_add(cap - 1))))
}

pub struct Part {
    pub status: u16,
    pub mime: &'static str,
    pub accept_ranges: bool,
    pub content_range: Option<String>,
    pub length: u64,
    pub bytes: Vec<u8>,
}
impl Part {
    pub fn error(status: u16) -> Self {
        Self {
            status,
            mime: "text/plain",
            accept_ranges: false,
            content_range: None,
            length: 0,
            bytes: vec![],
        }
    }
}

impl Core {
    fn validate_preview_url(&self, raw: &str) -> Result<Url> {
        #[cfg(test)]
        for origin in [
            self.inner.api_origin_override.as_deref(),
            self.inner.web_api_origin_override.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if let (Ok(url), Ok(base)) = (Url::parse(raw), Url::parse(origin)) {
                if url.origin() == base.origin() {
                    return Ok(url);
                }
            }
        }
        validated_url(raw)
    }

    async fn play_video_list(
        &self,
        fid: &str,
        generation: u64,
        secret_token: Option<&str>,
    ) -> Result<Value> {
        let headers: Vec<(&str, &str)> = secret_token
            .map(|t| vec![(crate::vault::SECRET_AUTH_HEADER, t)])
            .unwrap_or_default();
        let body = json!({
            "fid": fid,
            "resolutions": "low,normal,high,super,2k,4k",
            "supports": "fmp4,m3u8",
        });
        match self
            .request_with_headers(
                generation,
                reqwest::Method::POST,
                "/1/clouddrive/file/v2/play",
                &[],
                Some(body.clone()),
                &headers,
            )
            .await
        {
            Ok(v) => Ok(v),
            Err(e) if secret_token.is_some() && e.biz_code == Some(24005) => {
                self.clear_secret_token_in_session(generation);
                Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请重新输入密码解锁"))
            }
            Err(e)
                if e.biz_code == Some(21002)
                    || (e.http_status == Some(400)
                        && matches!(
                            e.code.as_str(),
                            "VIDEO_TRANSCODING" | "INVALID_ARG" | "SERVER" | "UNKNOWN"
                        )) =>
            {
                match self
                    .request_web_with_headers(
                        generation,
                        reqwest::Method::POST,
                        "/1/clouddrive/file/v2/play",
                        &[],
                        Some(body),
                        &headers,
                    )
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e2) if secret_token.is_some() && e2.biz_code == Some(24005) => {
                        self.clear_secret_token_in_session(generation);
                        Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请重新输入密码解锁"))
                    }
                    Err(e2) => Err(e2),
                }
            }
            Err(e) => Err(e),
        }
    }

    async fn preview_source(&self, fid: &str, generation: u64, secret_token: Option<&str>) -> Result<Value> {
        let headers: Vec<(&str, &str)> = secret_token
            .map(|t| vec![(crate::vault::SECRET_AUTH_HEADER, t)])
            .unwrap_or_default();
        let answer = match self
            .request_with_headers(
                generation,
                reqwest::Method::POST,
                "/1/clouddrive/file/download",
                &[],
                Some(json!({"fids":[fid],"support_error_code":["41060"]})),
                &headers,
            )
            .await
        {
            Ok(v) => v,
            Err(e) if secret_token.is_some() && e.biz_code == Some(24005) => {
                self.clear_secret_token_in_session(generation);
                return Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请重新输入密码解锁"));
            }
            Err(e) => return Err(e),
        };
        let list = answer["data"]
            .as_array()
            .or_else(|| answer["data"]["list"].as_array())
            .ok_or_else(bad)?;
        list.iter()
            .find(|r| r["fid"] == fid || (list.len() == 1 && r["fid"].is_null()))
            .cloned()
            .ok_or_else(bad)
    }

    pub(crate) async fn preview_open(&self, p: Value) -> Result<Value> {
        let generation = self.request_generation(&p)?;
        let fid = p["fid"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .ok_or_else(bad)?;
        let (feature, mime) = format(p["name"].as_str().unwrap_or("")).ok_or_else(bad)?;
        let feature = if p["subtitle"] == true && p["name"].as_str().is_some_and(is_subtitle) {
            Feature::Subtitles
        } else {
            feature
        };
        let is_secret = p["secret"] == true;
        let run_open = Box::pin(async {
            self.account_key().ok_or_else(||Error::new("NEED_LOGIN","请先登录夸克网盘"))?;
            self.ensure_session(generation)?;
            let secret_token = if is_secret {
                Some(
                    self.secret_token_in_session(generation)
                        .ok_or_else(|| Error::new("SECRET_LOCKED", "隐私空间已锁定，请先输入隐私密码解锁"))?,
                )
            } else {
                None
            };
            if matches!(feature,Feature::Documents){
                return self.document_pages(fid,generation,secret_token.as_deref()).await;
            }
            if mime.starts_with("video/") {
                return Box::pin(self.start_video(fid,generation,&p,secret_token.as_deref())).await;
            }
            let rec=self.preview_source(fid,generation,secret_token.as_deref()).await?;
            let url=self.validate_preview_url(rec["download_url"].as_str().or_else(||rec["url"].as_str()).unwrap_or(""))?;
            if let Some(name)=rec["file_name"].as_str().or_else(||rec["name"].as_str()).filter(|n|!n.is_empty()){
                if matches!(feature,Feature::Subtitles) && !is_subtitle(name){return Err(bad());}
                if format(name).map(|(_,m)|m)!=Some(mime) { return Err(bad()); }
            }
            let size=rec["size"].as_u64().or_else(||rec["size"].as_str()?.parse().ok()).or_else(||p["size"].as_u64()).filter(|n|*n>0).ok_or_else(bad)?;
            if matches!(feature,Feature::Images) && size>IMAGE{return Err(Error::new("PREVIEW_SIZE","图片超过 16 MiB，请下载后查看"));}
            let token=uuid::Uuid::new_v4().simple().to_string();
            let grant=Arc::new(Grant{token:token.clone(),playlist:None,generation,fid:fid.to_owned(),url:Mutex::new(url),mime,size,feature,secret:is_secret,refresh:RefreshKind::Download,touched:Mutex::new(Instant::now()),slots:Semaphore::new(3),active:Default::default()});
            if matches!(feature,Feature::Subtitles){
                if size>2*1024*1024{return Err(Error::new("PREVIEW_SIZE","请选择小于 2 MiB 的字幕文件"));}
                let data=self.fetch_part(&grant,0,size-1).await?;
                if is_secret && self.secret_token_in_session(generation).is_none() {
                    return Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请先输入隐私密码解锁"));
                }
                use base64::Engine;
                return Ok(json!({"mime":mime,"encoded":base64::engine::general_purpose::STANDARD.encode(data)}));
            }
            if matches!(feature,Feature::Text){
                let data=self.fetch_part(&grant,0,size.min(TEXT)-1).await?;
                if is_secret && self.secret_token_in_session(generation).is_none() {
                    return Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请先输入隐私密码解锁"));
                }
                let txt=match std::str::from_utf8(&data){
                    Ok(v)=>v,Err(e) if size>TEXT && e.error_len().is_none()=>std::str::from_utf8(&data[..e.valid_up_to()]).map_err(|_| bad())?,
                    _=>return Err(Error::new("PREVIEW","目前仅支持 UTF-8 文本，请下载原文件查看")),
                };
                if txt.contains('\0'){return Err(bad());}
                return Ok(json!({"mime":mime,"text":txt.trim_start_matches('\u{feff}'),"truncated":size>TEXT}));
            }
            self.publish(grant)?;
            Ok(json!({"ticket":token,"mime":mime,"size":size}))
        });
        self.run_feature(feature, async {
            if is_secret {
                self.run_feature(Feature::PrivacySpace, run_open).await
            } else {
                run_open.await
            }
        }).await
    }

    pub(crate) fn preview_close(&self, p: Value) -> Result<Value> {
        self.lock_state().previews.retain(|g| {
            if p["ticket"] == g.token {
                g.revoke();
                false
            } else {
                true
            }
        });
        Ok(Value::Null)
    }

    /// Send an upstream preview GET with controlled redirect handling (up to 4 hops).
    /// Every redirect target is re-validated through `validate_preview_url`, and cookies
    /// are attached only when the current hop host ends with `.quark.cn` or `.uc.cn`.
    async fn send_preview_get(
        &self,
        initial_url: &Url,
        generation: u64,
        byte_range: Option<(u64, u64)>,
    ) -> Result<reqwest::Response> {
        const MAX_REDIRECTS: usize = 4;
        let mut current = initial_url.clone();
        for hop in 0..=MAX_REDIRECTS {
            self.ensure_session(generation)?;
            let mut req = self
                .http_client()
                .get(current.clone())
                .timeout(Duration::from_secs(30))
                .header(header::REFERER, "https://pan.quark.cn/")
                .header(header::ACCEPT_ENCODING, "identity");
            if let Some((start, end)) = byte_range {
                req = req.header(header::RANGE, format!("bytes={start}-{end}"));
            }
            if current.host_str().is_some_and(|s| {
                let h = s.to_ascii_lowercase();
                h.ends_with(".quark.cn") || h.ends_with(".uc.cn")
            }) {
                let cookie = self.cookie_header_for_url(&current);
                self.ensure_session(generation)?;
                if !cookie.is_empty() {
                    let mut value = header::HeaderValue::from_str(&cookie).map_err(|_| bad())?;
                    value.set_sensitive(true);
                    req = req.header(header::COOKIE, value);
                }
            }
            let res = req.send().await.map_err(|_| bad())?;
            if matches!(res.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                if hop == MAX_REDIRECTS {
                    return Err(bad());
                }
                let loc = res
                    .headers()
                    .get(header::LOCATION)
                    .and_then(|h| h.to_str().ok())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(bad)?;
                let joined = current.join(loc).map_err(|_| bad())?;
                current = self.validate_preview_url(joined.as_str())?;
                continue;
            }
            return Ok(res);
        }
        Err(bad())
    }

    async fn probe_media_total_size(&self, url: &Url, generation: u64) -> Result<u64> {
        let res = self
            .send_preview_get(url, generation, Some((0, 0)))
            .await?;
        match res.status().as_u16() {
            206 => res
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|h| h.to_str().ok())
                .and_then(parse_content_range_total)
                .ok_or_else(bad),
            200 => res.content_length().filter(|&n| n > 0).ok_or_else(bad),
            _ => Err(bad()),
        }
    }

    async fn fetch_part(&self, g: &Grant, start: u64, end: u64) -> Result<Vec<u8>> {
        let mut url = g.url.lock().unwrap().clone();
        for attempt in 0..=1 {
            let mut res = self
                .send_preview_get(&url, g.generation, Some((start, end)))
                .await?;
            let length = end - start + 1;
            match res.status().as_u16() {
                206 if res
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|h| h.to_str().ok())
                    == Some(&format!("bytes {start}-{end}/{}", g.size)) => {}
                200 if start == 0 && length == g.size => {}
                401 | 403 if attempt == 0 => {
                    let current = g.url.lock().unwrap().clone();
                    if current != url {
                        url = current;
                        continue;
                    }
                    let sec = if g.secret {
                        if !self.feature_enabled(Feature::PrivacySpace) {
                            return Err(super::features::disabled());
                        }
                        Some(self.secret_token_in_session(g.generation).ok_or_else(gone)?)
                    } else {
                        None
                    };
                    let refreshed = match &g.refresh {
                        RefreshKind::Download => {
                            let rec = self
                                .preview_source(&g.fid, g.generation, sec.as_deref())
                                .await?;
                            self.validate_preview_url(
                                rec["download_url"]
                                    .as_str()
                                    .or_else(|| rec["url"].as_str())
                                    .unwrap_or(""),
                            )?
                        }
                        RefreshKind::PlayDirect { quality } => {
                            let env = self
                                .play_video_list(&g.fid, g.generation, sec.as_deref())
                                .await?;
                            self.select_refreshed_direct_mp4(&env["data"], quality, g.size)
                                .ok_or_else(bad)?
                        }
                    };
                    *g.url.lock().unwrap() = refreshed.clone();
                    url = refreshed;
                    continue;
                }
                _ => return Err(bad()),
            }
            if res.content_length().is_some_and(|n| n != length) {
                return Err(bad());
            }
            let mut data = Vec::with_capacity(length as usize);
            while let Some(chunk) = res.chunk().await.map_err(|_| bad())? {
                if data.len() + chunk.len() > length as usize {
                    return Err(bad());
                }
                data.extend_from_slice(&chunk);
            }
            self.ensure_session(g.generation)?;
            return if data.len() == length as usize {
                Ok(data)
            } else {
                Err(bad())
            };
        }
        Err(bad())
    }

    pub async fn preview_part(&self, id: &str, header: Option<&str>, head: bool) -> Part {
        let (id, resource) = id.split_once('/').unwrap_or((id, ""));
        let grant = {
            let state = self.lock_state();
            let Some(g) = state
                .previews
                .iter()
                .find(|g| g.token == id && g.active_at(true))
            else {
                return Part::error(404);
            };
            g.clone()
        };
        let g = &*grant;
        let serve = Box::pin(async {
            self.ensure_session(g.generation)?;
            if g.secret {
                self.secret_token_in_session(g.generation)
                    .ok_or_else(gone)?;
            }
            if let Some(hls) = &g.playlist {
                let _slot = g.slots.acquire().await.map_err(|_| gone())?;
                if matches!(g.feature, Feature::Documents) {
                    let part = hls
                        .parts
                        .get(resource.parse::<usize>().map_err(|_| bad())?)
                        .ok_or_else(bad)?;
                    let data = self
                        .media_bytes(&part.url, g.generation, 12 * 1024 * 1024)
                        .await?;
                    if g.secret {
                        self.secret_token_in_session(g.generation)
                            .ok_or_else(gone)?;
                    }
                    let mime = page_type(&data).ok_or_else(bad)?;
                    return Ok(Part {
                        status: 200,
                        mime,
                        accept_ranges: false,
                        length: data.len() as u64,
                        content_range: None,
                        bytes: if head { vec![] } else { data },
                    });
                }
                if resource == "play.m3u8" {
                    return Ok(Part {
                        status: 200,
                        mime: g.mime,
                        accept_ranges: false,
                        length: hls.local.len() as u64,
                        content_range: None,
                        bytes: if head { vec![] } else { hls.local.clone() },
                    });
                }
                let part = hls
                    .parts
                    .get(resource.parse::<usize>().map_err(|_| bad())?)
                    .ok_or_else(bad)?;
                // Always fetch the part's fixed upstream byte_range (never let a client
                // Range header escape or override `part.byte_range`).
                let body = self
                    .media_bytes_range(&part.url, g.generation, 24 * 1024 * 1024, part.byte_range)
                    .await?;
                if g.secret {
                    self.secret_token_in_session(g.generation)
                        .ok_or_else(gone)?;
                }
                let kind = if body.first() == Some(&0x47) {
                    "video/mp2t"
                } else {
                    "video/mp4"
                };
                if let Some(h) = header {
                    let total = body.len() as u64;
                    let Some((rs, re)) = range(Some(h), total, 24 * 1024 * 1024) else {
                        return Ok(Part {
                            content_range: Some(format!("bytes */{total}")),
                            ..Part::error(416)
                        });
                    };
                    let slice = body[rs as usize..=re as usize].to_vec();
                    return Ok(Part {
                        status: 206,
                        mime: kind,
                        accept_ranges: true,
                        length: slice.len() as u64,
                        content_range: Some(format!("bytes {rs}-{re}/{total}")),
                        bytes: if head { vec![] } else { slice },
                    });
                }
                return Ok(Part {
                    status: 200,
                    mime: kind,
                    accept_ranges: true,
                    length: body.len() as u64,
                    content_range: None,
                    bytes: if head { vec![] } else { body },
                });
            }
            if !resource.is_empty() {
                return Err(bad());
            }
            let cap = if head {
                g.size
            } else if matches!(g.feature, Feature::Images) || header.is_none() {
                IMAGE
            } else {
                SEGMENT
            };
            let Some((start, end)) = range(header, g.size, cap) else {
                return Ok(Part {
                    content_range: Some(format!("bytes */{}", g.size)),
                    ..Part::error(416)
                });
            };
            let _slot = g.slots.acquire().await.map_err(|_| gone())?;
            let bytes = if head {
                vec![]
            } else {
                self.fetch_part(g, start, end).await?
            };
            if g.secret {
                self.secret_token_in_session(g.generation)
                    .ok_or_else(gone)?;
            }
            let partial = header.is_some() || (end - start + 1) < g.size;
            Ok(Part {
                status: if partial { 206 } else { 200 },
                mime: g.mime,
                accept_ranges: true,
                content_range: partial.then(|| format!("bytes {start}-{end}/{}", g.size)),
                length: end - start + 1,
                bytes,
            })
        });
        let output = g
            .active
            .run(self.run_feature(g.feature, async {
                if g.secret {
                    self.run_feature(Feature::PrivacySpace, serve).await
                } else {
                    serve.await
                }
            }))
            .await;
        output.unwrap_or_else(|e| {
            let status = match e.code.as_str() {
                "ABORTED" | "FEATURE_DISABLED" | "NEED_LOGIN" | "SECRET_LOCKED" => 410,
                "RATE_LIMIT" => 503,
                "PREVIEW" | "NETWORK" | "TIMEOUT" | "SERVER" => 502,
                _ => 502,
            };
            Part::error(status)
        })
    }
}

struct PlaylistPart {
    url: Url,
    byte_range: Option<(u64, u64)>,
}

struct Playlist {
    local: Vec<u8>,
    parts: Vec<PlaylistPart>,
}

fn parse_hls_byterange(raw: &str) -> Result<(u64, Option<u64>)> {
    let trimmed = raw.trim();
    let (len_str, off_str) = match trimmed.split_once('@') {
        Some((l, o)) => (l, Some(o)),
        None => (trimmed, None),
    };
    let len = len_str.parse::<u64>().map_err(|_| bad())?;
    if len == 0 || len > 24 * 1024 * 1024 {
        return Err(bad());
    }
    let off = match off_str {
        Some(o) => Some(o.parse::<u64>().map_err(|_| bad())?),
        None => None,
    };
    Ok((len, off))
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let rest = header_val.trim().strip_prefix("bytes ")?;
    let (_, total_str) = rest.split_once('/')?;
    total_str.trim().parse::<u64>().ok().filter(|&n| n > 0)
}

fn parse_content_range(header_val: &str) -> Option<(u64, u64, Option<u64>)> {
    let (unit, rest) = header_val.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range_part, total_part) = rest.trim().split_once('/')?;
    let (start_str, end_str) = range_part.trim().split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    if start > end {
        return None;
    }
    let total_str = total_part.trim();
    let total = if total_str == "*" {
        None
    } else {
        let t = total_str.parse::<u64>().ok()?;
        if t == 0 || end >= t {
            return None;
        }
        Some(t)
    };
    Some((start, end, total))
}

fn extract_hls_quoted_attr<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("{key}=\"");
    let start = line.find(&needle)? + needle.len();
    let rest = &line[start..];
    let end = rest.find('"')?;
    Some(&rest[..end])
}

#[cfg(test)]
fn playlist(base: &Url, body: &str) -> Result<Playlist> {
    playlist_with(base, body, validated_url)
}

fn playlist_with(
    base: &Url,
    body: &str,
    validate: impl Fn(&str) -> Result<Url>,
) -> Result<Playlist> {
    // Regenerate every URI. Never return remote URLs, keys or arbitrary tags to the UI.
    let mut local = String::from("#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-PLAYLIST-TYPE:VOD\n");
    let mut parts: Vec<PlaylistPart> = Vec::new();
    let mut last_end_by_url: std::collections::HashMap<String, u64> = std::collections::HashMap::new();
    let mut pending_byterange: Option<(u64, Option<u64>)> = None;
    let mut duration = false;
    let mut has_segment = false;
    if body.lines().next().map(str::trim) != Some("#EXTM3U") {
        return Err(bad());
    }
    for line in body.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Some(v) = line.strip_prefix("#EXTINF:") {
            let n = v
                .split(',')
                .next()
                .unwrap_or("")
                .parse::<f64>()
                .map_err(|_| bad())?;
            if duration || !(0.0..=1200.).contains(&n) || n == 0.0 {
                return Err(bad());
            }
            duration = true;
            local.push_str(&format!("#EXTINF:{n},\n"));
        } else if let Some(v) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            let n = v.parse::<u32>().map_err(|_| bad())?;
            local.push_str(&format!("#EXT-X-TARGETDURATION:{n}\n"));
        } else if let Some(v) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            let n = v.parse::<u64>().map_err(|_| bad())?;
            local.push_str(&format!("#EXT-X-MEDIA-SEQUENCE:{n}\n"));
        } else if line == "#EXT-X-DISCONTINUITY" {
            local.push_str("#EXT-X-DISCONTINUITY\n");
        } else if let Some(v) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if pending_byterange.is_some() {
                return Err(bad());
            }
            let parsed = parse_hls_byterange(v)?;
            pending_byterange = Some(parsed);
        } else if line.starts_with("#EXT-X-KEY:")
            || line.starts_with("#EXT-X-STREAM-INF:")
            || line.starts_with("#EXT-X-SESSION-KEY:")
            || line.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
        {
            return Err(bad());
        } else {
            let init = line.starts_with("#EXT-X-MAP:");
            if line.starts_with('#') && !init {
                continue;
            }
            if init {
                let uri = extract_hls_quoted_attr(line, "URI").ok_or_else(bad)?;
                if uri.is_empty() || parts.len() >= 30000 {
                    return Err(bad());
                }
                let url = validate(base.join(uri).map_err(|_| bad())?.as_str())?;
                let map_byterange = if line.contains("BYTERANGE=") {
                    let raw_br = extract_hls_quoted_attr(line, "BYTERANGE").ok_or_else(bad)?;
                    let (len, off) = parse_hls_byterange(raw_br)?;
                    let start = off.unwrap_or(0);
                    let end = start.checked_add(len - 1).ok_or_else(bad)?;
                    last_end_by_url.insert(url.as_str().to_owned(), end.saturating_add(1));
                    Some((start, end))
                } else {
                    None
                };
                let id = parts.len();
                parts.push(PlaylistPart {
                    url,
                    byte_range: map_byterange,
                });
                // Strip BYTERANGE from rewritten manifest: each local index already maps
                // 1:1 to its resolved upstream `(url, byte_range)`.
                local.push_str(&format!("#EXT-X-MAP:URI=\"{id}\"\n"));
            } else if duration {
                duration = false;
                has_segment = true;
                let uri = line;
                if uri.is_empty() || parts.len() >= 30000 {
                    return Err(bad());
                }
                let url = validate(base.join(uri).map_err(|_| bad())?.as_str())?;
                let url_key = url.as_str().to_owned();
                let seg_range = if let Some((len, off)) = pending_byterange.take() {
                    let start = match off {
                        Some(o) => o,
                        None => *last_end_by_url.get(&url_key).ok_or_else(bad)?,
                    };
                    let end = start.checked_add(len - 1).ok_or_else(bad)?;
                    last_end_by_url.insert(url_key, end.saturating_add(1));
                    Some((start, end))
                } else {
                    None
                };
                let id = parts.len();
                parts.push(PlaylistPart {
                    url,
                    byte_range: seg_range,
                });
                local.push_str(&format!("{id}\n"));
            } else {
                return Err(bad());
            }
        }
    }
    if !has_segment || duration || pending_byterange.is_some() {
        return Err(bad());
    }
    local.push_str("#EXT-X-ENDLIST\n");
    Ok(Playlist {
        local: local.into_bytes(),
        parts,
    })
}

fn playable_stream_with(
    row: &Value,
    fallback_size: Option<u64>,
    validate: impl Fn(&str) -> Result<Url>,
) -> Option<(Url, bool, u64)> {
    if row["accessable"] != true || row["trans_status"] != "success" {
        return None;
    }
    let info = &row["video_info"];
    let url = validate(info["url"].as_str()?).ok()?;
    let fmt = info["format"].as_str()?.trim().to_ascii_lowercase();
    let url_is_m3u8 = url.path().to_ascii_lowercase().contains(".m3u8");
    match fmt.as_str() {
        "m3u8" | "hls" => Some((url, true, 0)),
        "fmp4" | "fmp4_av" if url_is_m3u8 => Some((url, true, 0)),
        "mp4" | "m4v" | "mov" | "webm" | "fmp4" => {
            // Only the original-quality stream may reuse source file `fallback_size`;
            // transcoded streams must have their own exact byte size (or be probed).
            let is_origin = row["resolution"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case("origin"));
            let size = parse_positive_u64(&info["size"])
                .or_else(|| is_origin.then_some(fallback_size).flatten())?;
            Some((url, false, size))
        }
        _ => None,
    }
}

/// Identifies a valid direct MP4/fMP4 stream row whose `video_info.size` is missing or 0,
/// so `start_video` can probe its exact upstream size via `Range: bytes=0-0`.
fn unprobed_direct_stream_with(
    row: &Value,
    validate: impl Fn(&str) -> Result<Url>,
) -> Option<Url> {
    if row["accessable"] != true || row["trans_status"] != "success" {
        return None;
    }
    let info = &row["video_info"];
    if parse_positive_u64(&info["size"]).is_some() {
        return None;
    }
    let url = validate(info["url"].as_str()?).ok()?;
    let fmt = info["format"].as_str()?.trim().to_ascii_lowercase();
    let url_is_m3u8 = url.path().to_ascii_lowercase().contains(".m3u8");
    match fmt.as_str() {
        "mp4" | "m4v" | "mov" | "webm" => Some(url),
        "fmp4" if !url_is_m3u8 => Some(url),
        _ => None,
    }
}

#[cfg(test)]
fn playable_stream(row: &Value) -> Option<(Url, bool, u64)> {
    playable_stream_with(row, None, validated_url)
}

fn select_refreshed_direct_mp4_with(
    data: &Value,
    quality: &str,
    expected_size: u64,
    validate: impl Fn(&str) -> Result<Url>,
) -> Option<Url> {
    let fallback_size = parse_positive_u64(&data["size"]).or(Some(expected_size));
    data["video_list"]
        .as_array()?
        .iter()
        .take(24)
        .filter(|row| row["resolution"].as_str() == Some(quality))
        .find_map(|row| {
            if let Some((url, is_hls, size)) = playable_stream_with(row, fallback_size, &validate) {
                (!is_hls && size == expected_size).then_some(url)
            } else {
                unprobed_direct_stream_with(row, &validate)
            }
        })
}

#[cfg(test)]
fn choices(data: &Value) -> Vec<Value> {
    choices_with_fallback(data, None, validated_url)
}

fn choices_with_fallback<F>(data: &Value, fallback_size: Option<u64>, validate: F) -> Vec<Value>
where
    F: Fn(&str) -> Result<Url>,
{
    let effective_fallback = parse_positive_u64(&data["size"]).or(fallback_size);
    let mut out: Vec<Value> = vec![];
    for row in data["video_list"].as_array().into_iter().flatten().take(24) {
        let code = row["resolution"].as_str().unwrap_or("");
        if code.is_empty()
            || code.len() > 20
            || !code.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            continue;
        }
        let info = &row["video_info"];
        let allowed = row["accessable"] == true;
        let playable = playable_stream_with(row, effective_fallback, &validate).is_some();
        let member = match row["member_right"]
            .as_str()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "svip" => "SVIP",
            "vip" => "VIP",
            "normal" => "普通",
            "88vip" => "88VIP",
            _ => "会员",
        };
        let reason = if playable {
            ""
        } else if !row["accessable"].is_boolean() {
            "权益待确认"
        } else if !allowed && member != "普通" {
            "需相应权益"
        } else if !allowed {
            "当前不可用"
        } else if matches!(
            row["trans_status"].as_str(),
            Some("failed" | "fail" | "error")
        ) {
            "转码失败"
        } else if row["trans_status"] != "success" {
            "转码中"
        } else if info["url"].as_str().is_none_or(|s| s.trim().is_empty()) {
            "当前画质暂不可用"
        } else {
            "格式暂不支持"
        };
        let option = json!({"code":code,"enabled":playable,"member":member,"height":info["height"].as_u64(),
            "reason":reason});
        if let Some(existing) = out.iter_mut().find(|v| v["code"] == code) {
            if playable && existing["enabled"] != true {
                *existing = option;
            }
        } else {
            out.push(option);
        }
    }
    out
}
impl Core {
    fn select_refreshed_direct_mp4(
        &self,
        data: &Value,
        quality: &str,
        expected_size: u64,
    ) -> Option<Url> {
        select_refreshed_direct_mp4_with(data, quality, expected_size, |raw| {
            self.validate_preview_url(raw)
        })
    }

    async fn media_bytes(&self, url: &Url, generation: u64, limit: usize) -> Result<Vec<u8>> {
        self.media_bytes_range_with_url(url, generation, limit, None)
            .await
            .map(|(bytes, _)| bytes)
    }

    async fn media_bytes_with_url(
        &self,
        url: &Url,
        generation: u64,
        limit: usize,
    ) -> Result<(Vec<u8>, Url)> {
        self.media_bytes_range_with_url(url, generation, limit, None)
            .await
    }

    async fn media_bytes_range(
        &self,
        url: &Url,
        generation: u64,
        limit: usize,
        byte_range: Option<(u64, u64)>,
    ) -> Result<Vec<u8>> {
        self.media_bytes_range_with_url(url, generation, limit, byte_range)
            .await
            .map(|(bytes, _)| bytes)
    }

    async fn media_bytes_range_with_url(
        &self,
        url: &Url,
        generation: u64,
        limit: usize,
        byte_range: Option<(u64, u64)>,
    ) -> Result<(Vec<u8>, Url)> {
        let mut response = self.send_preview_get(url, generation, byte_range).await?;
        let final_url = response.url().clone();
        let status = response.status().as_u16();
        let ok_status = match byte_range {
            Some(_) => status == 206 || status == 200,
            None => status == 200,
        };
        if !ok_status || response.content_length().is_some_and(|n| n > limit as u64) {
            return Err(bad());
        }
        let expected_range_len = if let Some((expected_start, expected_end)) = byte_range {
            let expected_len = expected_end
                .checked_sub(expected_start)
                .and_then(|d| d.checked_add(1))
                .ok_or_else(bad)?;
            let expected_len_usize = usize::try_from(expected_len).map_err(|_| bad())?;
            if expected_len_usize > limit {
                return Err(bad());
            }
            if status == 206 {
                let (actual_start, actual_end, _total) = response
                    .headers()
                    .get(header::CONTENT_RANGE)
                    .and_then(|h| h.to_str().ok())
                    .and_then(parse_content_range)
                    .ok_or_else(bad)?;
                if actual_start != expected_start || actual_end != expected_end {
                    return Err(bad());
                }
                if response.content_length().is_some_and(|n| n != expected_len) {
                    return Err(bad());
                }
            } else if response.content_length().is_some_and(|n| n <= expected_end) {
                return Err(bad());
            }
            Some(expected_len_usize)
        } else {
            None
        };
        let declared_len = response.content_length();
        let mut out = vec![];
        while let Some(b) = response.chunk().await.map_err(|_| bad())? {
            if out.len() + b.len() > limit {
                return Err(bad());
            }
            out.extend_from_slice(&b);
        }
        self.ensure_session(generation)?;
        if declared_len.is_some_and(|n| n != out.len() as u64) {
            return Err(bad());
        }
        if let Some((start, end)) = byte_range {
            if status == 206 {
                if expected_range_len.is_some_and(|n| out.len() != n) {
                    return Err(bad());
                }
            } else {
                let s = usize::try_from(start).map_err(|_| bad())?;
                let e = usize::try_from(end).map_err(|_| bad())?;
                out = out.get(s..=e).ok_or_else(bad)?.to_vec();
            }
        }
        Ok((out, final_url))
    }

    pub(crate) async fn small_digest(&self, generation: u64, fid: &str) -> Result<Value> {
        use sha2::{Digest, Sha256};
        let rec = self.preview_source(fid, generation, None).await?;
        let size = super::files::number(&rec["size"], -1);
        if !(1..=4 * 1024 * 1024).contains(&size) {
            return Err(Error::new("PREVIEW_SIZE", "仅支持核对 4 MiB 以内的小文件"));
        }
        let size = size as u64;
        let g = Grant {
            token: String::new(),
            generation,
            fid: fid.to_owned(),
            url: Mutex::new(validated_url(rec["download_url"].as_str().unwrap_or(""))?),
            mime: "application/octet-stream",
            size,
            feature: Feature::Duplicates,
            secret: false,
            refresh: RefreshKind::Download,
            playlist: None,
            touched: Mutex::new(Instant::now()),
            slots: Semaphore::new(1),
            active: Default::default(),
        };
        let data = self.fetch_part(&g, 0, size - 1).await?;
        Ok(json!({"sha256":hex::encode(Sha256::digest(data)),"size":size}))
    }

    async fn document_pages(&self, fid: &str, generation: u64, secret_token: Option<&str>) -> Result<Value> {
        let headers: Vec<(&str, &str)> = secret_token
            .map(|t| vec![(crate::vault::SECRET_AUTH_HEADER, t)])
            .unwrap_or_default();
        let env = match self
            .request_with_headers(
                generation,
                reqwest::Method::POST,
                "/1/clouddrive/doc/preview_image",
                &[],
                Some(json!({"fetch_page_img_cnt":50,"fid":fid})),
                &headers,
            )
            .await
        {
            Ok(v) => v,
            Err(e) if secret_token.is_some() && e.biz_code == Some(24005) => {
                self.clear_secret_token_in_session(generation);
                return Err(Error::new("SECRET_LOCKED", "隐私空间已锁定，请重新输入密码解锁"));
            }
            Err(e) => return Err(e),
        };
        let data = &env["data"];
        let pending = data["trans_status"] == "RUNNING";
        let parts = data["page_images"]
            .as_array()
            .into_iter()
            .flatten()
            .take(50)
            .map(|p| {
                validated_url(p["img_url"].as_str().unwrap_or("")).map(|url| PlaylistPart {
                    url,
                    byte_range: None,
                })
            })
            .collect::<Result<Vec<_>>>()?;
        if parts.is_empty() {
            return Err(Error::new(
                "PREVIEW",
                if pending {
                    "文档正在转换，请稍后重新加载"
                } else {
                    "官方暂未提供可读页面，请检查文件格式、加密状态或账号权限"
                },
            ));
        }
        let pages = parts.len();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let first_url = parts[0].url.clone();
        self.publish(Arc::new(Grant {
            token: token.clone(),
            generation,
            fid: fid.into(),
            url: Mutex::new(first_url),
            mime: "application/x-quark-pages",
            size: 0,
            feature: Feature::Documents,
            secret: secret_token.is_some(),
            refresh: RefreshKind::Download,
            playlist: Some(Playlist {
                local: vec![],
                parts,
            }),
            touched: Mutex::new(Instant::now()),
            slots: Semaphore::new(2),
            active: Default::default(),
        }))?;
        Ok(
            json!({"ticket":token,"mime":"application/x-quark-pages","pages":pages,"pending":pending}),
        )
    }

    async fn start_video_direct_download(
        &self,
        fid: &str,
        generation: u64,
        p: &Value,
        secret_token: Option<&str>,
        options: Vec<Value>,
    ) -> Result<Value> {
        let name = p["name"].as_str().unwrap_or("");
        // Windows WebView2 and Linux Chromium reject `video/quicktime` for `.mov`
        // even when the underlying H.264/AAC tracks play cleanly as `video/mp4`.
        let mime = match format(name).map(|(_, m)| m).unwrap_or("video/mp4") {
            "video/quicktime" => "video/mp4",
            other => other,
        };
        let rec = self.preview_source(fid, generation, secret_token).await?;
        let url = self.validate_preview_url(
            rec["download_url"]
                .as_str()
                .or_else(|| rec["url"].as_str())
                .unwrap_or(""),
        )?;
        let size = parse_positive_u64(&rec["size"])
            .or_else(|| parse_positive_u64(&p["size"]))
            .ok_or_else(bad)?;
        let token = uuid::Uuid::new_v4().simple().to_string();
        let grant = Arc::new(Grant {
            token: token.clone(),
            generation,
            fid: fid.to_owned(),
            url: Mutex::new(url),
            mime,
            size,
            playlist: None,
            feature: Feature::Media,
            secret: secret_token.is_some(),
            refresh: RefreshKind::Download,
            touched: Mutex::new(Instant::now()),
            slots: Semaphore::new(3),
            active: Default::default(),
        });
        self.publish(grant)?;
        Ok(json!({
            "ticket": token,
            "source": "direct",
            "mime": mime,
            "size": size,
            "quality": "origin",
            "qualities": options,
        }))
    }

    async fn start_video(&self, fid: &str, generation: u64, p: &Value, secret_token: Option<&str>) -> Result<Value> {
        let name = p["name"].as_str().unwrap_or("");
        let env = match self.play_video_list(fid, generation, secret_token).await {
            Ok(v) => v,
            Err(e)
                if matches!(
                    e.code.as_str(),
                    "NEED_LOGIN" | "ABORTED" | "SECRET_LOCKED" | "FEATURE_DISABLED"
                ) =>
            {
                return Err(e);
            }
            Err(e)
                if (e.biz_code == Some(21002)
                    || matches!(
                        e.code.as_str(),
                        "VIDEO_TRANSCODING" | "SERVER" | "INVALID_ARG" | "UNKNOWN"
                    ))
                    && is_native_video(name) =>
            {
                return self
                    .start_video_direct_download(fid, generation, p, secret_token, vec![])
                    .await;
            }
            Err(e) => return Err(e),
        };
        let mut data = env["data"].clone();
        let fallback_size =
            parse_positive_u64(&data["size"]).or_else(|| parse_positive_u64(&p["size"]));
        // Probe exact upstream byte size for transcoded direct MP4 streams whose
        // `video_info.size` is missing/0 so we never substitute source file size.
        if let Some(rows) = data["video_list"].as_array_mut() {
            let mut playable_resolutions: std::collections::HashSet<String> = rows
                .iter()
                .take(24)
                .filter(|row| {
                    playable_stream_with(row, fallback_size, |raw| self.validate_preview_url(raw))
                        .is_some()
                })
                .filter_map(|row| row["resolution"].as_str().map(str::to_owned))
                .collect();
            for row in rows.iter_mut().take(24) {
                let res_code = row["resolution"].as_str().unwrap_or("").to_owned();
                if res_code.is_empty() || playable_resolutions.contains(&res_code) {
                    continue;
                }
                let Some(url) =
                    unprobed_direct_stream_with(row, |raw| self.validate_preview_url(raw))
                else {
                    continue;
                };
                match self.probe_media_total_size(&url, generation).await {
                    Ok(total) => {
                        row["video_info"]["size"] = json!(total);
                        playable_resolutions.insert(res_code);
                    }
                    Err(e)
                        if matches!(
                            e.code.as_str(),
                            "ABORTED" | "NEED_LOGIN" | "FEATURE_DISABLED" | "SECRET_LOCKED"
                        ) =>
                    {
                        return Err(e);
                    }
                    Err(_) => {}
                }
            }
        }
        let options =
            choices_with_fallback(&data, fallback_size, |raw| self.validate_preview_url(raw));
        let any_enabled = options.iter().any(|v| v["enabled"] == true);
        if !any_enabled {
            if is_native_video(name) {
                return self
                    .start_video_direct_download(fid, generation, p, secret_token, options)
                    .await;
            }
            return Ok(json!({"mime":"video/mp4","qualities":options,"unavailable":true}));
        }
        let requested = p["quality"].as_str().unwrap_or("");
        let mut candidate_codes: Vec<String> = Vec::new();
        if !requested.is_empty() {
            if let Some(exact) = options
                .iter()
                .filter(|v| v["enabled"] == true && v["code"] == requested)
                .max_by_key(|v| v["height"].as_u64().unwrap_or_default())
            {
                if let Some(code) = exact["code"].as_str() {
                    candidate_codes.push(code.to_owned());
                }
            } else if options.iter().any(|v| v["code"] == requested) {
                // Caller explicitly selected a disabled/locked quality present in `options`.
                return Ok(json!({"mime":"video/mp4","qualities":options,"unavailable":true}));
            }
        }
        if candidate_codes.is_empty() {
            // Auto mode (or requested quality absent from `options`, e.g. `"origin"` after
            // direct fallback reload or `"super"` carried across continuous playback):
            // iterate over accessible playable quality tiers from highest to lowest.
            let mut enabled: Vec<&Value> =
                options.iter().filter(|v| v["enabled"] == true).collect();
            enabled.sort_by_key(|v| std::cmp::Reverse(v["height"].as_u64().unwrap_or_default()));
            for opt in enabled {
                if let Some(code) = opt["code"].as_str().filter(|s| !s.is_empty()) {
                    candidate_codes.push(code.to_owned());
                }
            }
        }
        if candidate_codes.is_empty() {
            return Ok(json!({"mime":"video/mp4","qualities":options,"unavailable":true}));
        }
        let rows = data["video_list"].as_array().ok_or_else(bad)?;
        for tier_code in candidate_codes {
            // Preserve all format candidates per quality tier:
            // 1) HLS (`m3u8`), 2) known-size direct MP4, 3) unprobed (`size == 0`) direct MP4
            // probed via `Range: bytes=0-0` only when HLS/known-size candidates fail.
            let mut hls_urls: Vec<Url> = Vec::new();
            let mut direct_known: Vec<(Url, u64)> = Vec::new();
            let mut direct_unprobed: Vec<Url> = Vec::new();
            for row in rows
                .iter()
                .take(24)
                .filter(|row| row["resolution"].as_str() == Some(tier_code.as_str()))
            {
                if let Some((url, is_hls, size)) =
                    playable_stream_with(row, fallback_size, |raw| self.validate_preview_url(raw))
                {
                    if is_hls {
                        hls_urls.push(url);
                    } else {
                        direct_known.push((url, size));
                    }
                } else if let Some(url) =
                    unprobed_direct_stream_with(row, |raw| self.validate_preview_url(raw))
                {
                    direct_unprobed.push(url);
                }
            }
            for url in &hls_urls {
                let (manifest, final_url) =
                    match self.media_bytes_with_url(url, generation, 4 * 1024 * 1024).await {
                        Ok(res) => res,
                        Err(e)
                            if matches!(
                                e.code.as_str(),
                                "ABORTED" | "NEED_LOGIN" | "FEATURE_DISABLED" | "SECRET_LOCKED"
                            ) =>
                        {
                            return Err(e);
                        }
                        Err(_) => continue,
                    };
                let Ok(text) = std::str::from_utf8(&manifest) else {
                    continue;
                };
                let Ok(hls) =
                    playlist_with(&final_url, text, |raw| self.validate_preview_url(raw))
                else {
                    continue;
                };
                let token = uuid::Uuid::new_v4().simple().to_string();
                let grant = Arc::new(Grant {
                    token: token.clone(),
                    generation,
                    fid: fid.to_owned(),
                    url: Mutex::new(final_url),
                    mime: "application/vnd.apple.mpegurl",
                    size: 0,
                    playlist: Some(hls),
                    feature: Feature::Media,
                    secret: secret_token.is_some(),
                    refresh: RefreshKind::Download,
                    touched: Mutex::new(Instant::now()),
                    slots: Semaphore::new(2),
                    active: Default::default(),
                });
                self.publish(grant)?;
                return Ok(json!({
                    "ticket": token,
                    "source": "hls",
                    "mime": "video/mp4",
                    "quality": tier_code,
                    "qualities": options,
                }));
            }
            if let Some((url, direct_size)) = direct_known.into_iter().next() {
                let token = uuid::Uuid::new_v4().simple().to_string();
                let grant = Arc::new(Grant {
                    token: token.clone(),
                    generation,
                    fid: fid.to_owned(),
                    url: Mutex::new(url),
                    mime: "video/mp4",
                    size: direct_size,
                    playlist: None,
                    feature: Feature::Media,
                    secret: secret_token.is_some(),
                    refresh: RefreshKind::PlayDirect {
                        quality: tier_code.clone(),
                    },
                    touched: Mutex::new(Instant::now()),
                    slots: Semaphore::new(3),
                    active: Default::default(),
                });
                self.publish(grant)?;
                return Ok(json!({
                    "ticket": token,
                    "source": "direct",
                    "mime": "video/mp4",
                    "size": direct_size,
                    "quality": tier_code,
                    "qualities": options,
                }));
            }
            for url in direct_unprobed {
                match self.probe_media_total_size(&url, generation).await {
                    Ok(probed_size) => {
                        let token = uuid::Uuid::new_v4().simple().to_string();
                        let grant = Arc::new(Grant {
                            token: token.clone(),
                            generation,
                            fid: fid.to_owned(),
                            url: Mutex::new(url),
                            mime: "video/mp4",
                            size: probed_size,
                            playlist: None,
                            feature: Feature::Media,
                            secret: secret_token.is_some(),
                            refresh: RefreshKind::PlayDirect {
                                quality: tier_code.clone(),
                            },
                            touched: Mutex::new(Instant::now()),
                            slots: Semaphore::new(3),
                            active: Default::default(),
                        });
                        self.publish(grant)?;
                        return Ok(json!({
                            "ticket": token,
                            "source": "direct",
                            "mime": "video/mp4",
                            "size": probed_size,
                            "quality": tier_code,
                            "qualities": options,
                        }));
                    }
                    Err(e)
                        if matches!(
                            e.code.as_str(),
                            "ABORTED" | "NEED_LOGIN" | "FEATURE_DISABLED" | "SECRET_LOCKED"
                        ) =>
                    {
                        return Err(e);
                    }
                    Err(_) => continue,
                }
            }
        }
        if is_native_video(name) {
            return self
                .start_video_direct_download(fid, generation, p, secret_token, options)
                .await;
        }
        Err(bad())
    }

    fn publish(&self, grant: Arc<Grant>) -> Result<()> {
        let mut state = self.lock_state();
        if grant.generation != state.session_generation
            || !grant
                .feature
                .enabled(&super::session::settings(&state.document))
            || (grant.secret
                && (!Feature::PrivacySpace.enabled(&super::session::settings(&state.document))
                    || !state
                        .secret_token
                        .as_ref()
                        .is_some_and(|(g, tok)| *g == grant.generation && !tok.is_empty())))
        {
            return Err(gone());
        }
        state.previews.retain(|g| {
            let keep = g.active_at(false);
            if !keep {
                g.revoke();
            }
            keep
        });
        if state.previews.len() >= 4 {
            state.previews.remove(0).revoke();
        }
        state.previews.push(grant);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn seek_bounds_and_original_formats() {
        assert_eq!(range(Some("bytes=0-1"), 90, 10), Some((0, 1)));
        assert_eq!(range(Some("bytes=70-"), 90, 10), Some((70, 79)));
        assert_eq!(range(Some("bytes=-8"), 90, 10), Some((82, 89)));
        assert_eq!(range(Some("bytes=-50"), 90, 10), Some((80, 89)));
        assert_eq!(range(Some("bytes=89-999"), 90, 10), Some((89, 89)));
        for h in [
            "bytes=3-1",
            "bytes=90-",
            "bytes=0-1,3-9",
            "bytes=-0",
            "bytes=-",
            "items=1-2",
        ] {
            assert!(range(Some(h), 90, 10).is_none());
        }
        assert!(matches!(format("x.PDF"), Some((Feature::Documents, _))));
        assert!(matches!(format("x.docx"), Some((Feature::Documents, _))));
        for n in ["x.svg", "x.pdf.js", "x.html", "x.mp4.exe"] {
            assert!(format(n).is_none());
        }
        assert!(validated_url("https://a.drive.quark.cn/a").is_ok());
        assert_eq!(
            validated_url("http://a.quark.cn/v.m3u8").unwrap().as_str(),
            "https://a.quark.cn/v.m3u8"
        );
        assert_eq!(
            validated_url("http://cdn.alicdn.com/s.mp4").unwrap().as_str(),
            "https://cdn.alicdn.com/s.mp4"
        );
        assert!(validated_url("https://edge.alikunlun.com/p.m3u8").is_ok());
        for s in [
            "http://example.net/a",
            "https://quark.cn.example.org",
            "https://example.net",
            "file:///home",
            "https://127.0.0.1/",
        ] {
            assert!(validated_url(s).is_err());
        }
    }
    #[test]
    fn playlists_only_expose_local_indices() {
        let base = Url::parse("https://a.quark.cn/v/playlist.m3u8").unwrap();
        let hls = playlist(&base, "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXT-X-MAP:URI=\"init.mp4?signature=hidden\"\n#EXTINF:4,title\nvideo/segment.ts?token=hidden\n#EXT-X-ENDLIST").unwrap();
        let manifest = String::from_utf8(hls.local).unwrap();
        assert!(manifest.contains("#EXT-X-MAP:URI=\"0\""));
        assert!(manifest.contains("#EXTINF:4,\n1\n#EXT-X-ENDLIST"));
        assert!(!manifest.contains("hidden") && !manifest.contains("quark.cn"));
        assert_eq!(hls.parts[1].url.path(), "/v/video/segment.ts");
        for invalid in [
            "#EXTINF:4,\nhttps://other.example/s.ts",
            "#EXTINF:4,\n//127.0.0.1/s.ts",
            "#EXT-X-STREAM-INF:BANDWIDTH=1024\nanother.m3u8",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"key\"\n#EXTINF:4,\na.ts",
            "#EXT-X-MAP:URI=\"init.mp4\"",
            "#EXT-X-BYTERANGE:bad\n#EXTINF:2,\na.ts",
            "#EXT-X-BYTERANGE:0@0\n#EXTINF:2,\na.ts",
            "#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"bad\"\n#EXTINF:2,\na.ts",
            "#EXTINF:4,\n#EXTINF:4,\na.ts",
            "#EXTINF:NaN,\na.ts",
            "#EXTINF:4,",
        ] {
            assert!(playlist(&base, &format!("#EXTM3U\n{invalid}")).is_err());
        }
    }

    #[test]
    fn quality_requires_a_grant_and_finished_supported_format() {
        let info = json!({"format":"m3u8","url":"https://a.quark.cn/hidden","height":720});
        let data = json!({"video_list":[
            {"resolution":"high","member_right":"svip","accessable":false,"trans_status":"success","video_info":info},
            {"resolution":"origin","member_right":"vip","trans_status":"success","video_info":info},
            {"resolution":"super","accessable":true,"trans_status":"pending","video_info":info},
            {"resolution":"4k","accessable":true,"trans_status":"success","video_info":{"format":"mp4","url":"https://a.quark.cn/hidden"}},
            {"resolution":"normal","accessable":true,"trans_status":"success","video_info":info},
            {"resolution":"normal","accessable":false,"trans_status":"success","video_info":info}
        ]});
        let options = choices(&data);
        assert_eq!(options.len(), 5);
        assert_eq!(options[0]["member"], "SVIP");
        assert_eq!(options[1]["reason"], "权益待确认");
        assert_eq!(options[2]["reason"], "转码中");
        assert!(options[..4].iter().all(|q| q["enabled"] == false));
        assert_eq!(options[4]["enabled"], true);
        assert!(!json!(options).to_string().contains("hidden"));

        // Direct MP4 stream with valid positive size is supported when no m3u8 is provided.
        let mp4_row = json!({
            "resolution": "origin",
            "accessable": true,
            "trans_status": "success",
            "video_info": { "format": "mp4", "url": "https://a.quark.cn/v.mp4", "size": 1048576 }
        });
        let (url, is_hls, size) = playable_stream(&mp4_row).expect("direct mp4 with size should be playable");
        assert!(!is_hls);
        assert_eq!(size, 1048576);
        assert_eq!(url.as_str(), "https://a.quark.cn/v.mp4");
        let mp4_choices = choices(&json!({"video_list": [mp4_row]}));
        assert_eq!(mp4_choices.len(), 1);
        assert_eq!(mp4_choices[0]["enabled"], true);
    }

    #[tokio::test]
    async fn tickets_cannot_outlive_module_or_session() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Core::open_no_proxy(tmp.path()).unwrap();
        let publish = || {
            let base = Url::parse("https://a.quark.cn/v.m3u8").unwrap();
            c.publish(Arc::new(Grant {
                token: "fixture".to_string(),
                generation: c.session_generation(),
                fid: "test".to_owned(),
                playlist: Some(playlist(&base, "#EXTM3U\n#EXTINF:2,\na.ts").unwrap()),
                url: Mutex::new(base),
                mime: "application/vnd.apple.mpegurl",
                size: 0,
                feature: Feature::Media,
                secret: false,
                refresh: RefreshKind::Download,
                touched: Mutex::new(Instant::now()),
                slots: Semaphore::new(2),
                active: Default::default(),
            }))
            .unwrap();
        };
        for end in ["settings.set", "auth.logout"] {
            c.call("settings.set", json!({"mediaPlayback":true}))
                .await
                .unwrap();
            publish();
            let other_request = c.lock_state().previews[0].clone();
            *other_request.touched.lock().unwrap() = Instant::now() - Duration::from_secs(1200);
            assert_eq!(
                c.preview_part("fixture/play.m3u8", None, false)
                    .await
                    .status,
                200
            );
            assert!(other_request.touched.lock().unwrap().elapsed() < Duration::from_secs(10));
            *other_request.touched.lock().unwrap() = Instant::now() - IDLE;
            assert_eq!(c.preview_part("fixture/play.m3u8", None, false).await.status, 404);
            publish();
            c.call(end, json!({"mediaPlayback":false})).await.unwrap();
            assert_eq!(
                c.preview_part("fixture/play.m3u8", None, false)
                    .await
                    .status,
                404
            );
        }
    }

    #[tokio::test]
    async fn disabled_previews_require_no_login_or_network() {
        let tmp = tempfile::tempdir().unwrap();
        let c = Core::open_no_proxy(tmp.path()).unwrap();
        for name in ["v.mp4", "a.flac", "b.jpg", "r.txt"] {
            let e = c
                .call("preview.open", json!({"fid":"example","name":name}))
                .await
                .unwrap_err();
            assert_eq!(e.code, "FEATURE_DISABLED");
        }
        assert_eq!(
            c.call("fs.category", json!({"cat":"video"}))
                .await
                .unwrap_err()
                .code,
            "FEATURE_DISABLED"
        );
        assert_eq!(c.preview_part("unknown", None, false).await.status, 404);
    }

    #[tokio::test]
    async fn fetch_part_writes_back_refreshed_url_to_grant() {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::atomic::{AtomicUsize, Ordering},
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let old_hits = Arc::new(AtomicUsize::new(0));
        let new_hits = Arc::new(AtomicUsize::new(0));
        let old_c = old_hits.clone();
        let new_c = new_hits.clone();
        let srv = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                if first_line.contains("/expired") {
                    old_c.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                } else {
                    new_c.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/8\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd");
                }
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let core = Core::open_no_proxy(tmp.path()).unwrap();
        let expired = Url::parse(&format!("http://{addr}/expired")).unwrap();
        let fresh = Url::parse(&format!("http://{addr}/fresh")).unwrap();
        let g = Grant {
            token: "t".into(),
            generation: core.session_generation(),
            fid: "f1".into(),
            url: Mutex::new(expired.clone()),
            mime: "audio/mpeg",
            size: 8,
            feature: Feature::Media,
            secret: false,
            refresh: RefreshKind::Download,
            playlist: None,
            touched: Mutex::new(Instant::now()),
            slots: Semaphore::new(2),
            active: Default::default(),
        };
        // Simulate a concurrent worker updating g.url before retry; fetch_part reuses updated g.url
        let g = Arc::new(g);
        let g_bg = g.clone();
        let fresh_bg = fresh.clone();
        let updater = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(10)).await;
            *g_bg.url.lock().unwrap() = fresh_bg;
        });
        updater.await.unwrap();
        let part1 = core.fetch_part(&g, 0, 3).await.unwrap();
        assert_eq!(part1, b"abcd");
        let part2 = core.fetch_part(&g, 0, 3).await.unwrap();
        assert_eq!(part2, b"abcd");
        assert_eq!(*g.url.lock().unwrap(), fresh);
        assert_eq!(old_hits.load(Ordering::SeqCst), 0);
        assert_eq!(new_hits.load(Ordering::SeqCst), 2);
        drop(srv);
    }

    #[tokio::test]
    async fn g15_direct_mp4_refreshes_via_v2_play_not_download() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let download_hits = Arc::new(AtomicUsize::new(0));
        let play_hits = Arc::new(AtomicUsize::new(0));
        let dl_bg = download_hits.clone();
        let play_bg = play_hits.clone();
        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            match path {
                "/1/clouddrive/file/download" => {
                    dl_bg.fetch_add(1, Ordering::SeqCst);
                    MockResponse::json(200, json!({"code": 0, "data": [{"fid": "v1", "download_url": format!("{origin}/orig.mp4"), "size": 9999}]}))
                }
                "/1/clouddrive/file/v2/play" => {
                    let n = play_bg.fetch_add(1, Ordering::SeqCst);
                    let mp4_path = if n == 0 { "/expired.mp4" } else { "/refreshed.mp4" };
                    MockResponse::json(
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "video_list": [
                                    {
                                        "resolution": "high",
                                        "accessable": true,
                                        "trans_status": "success",
                                        "video_info": {
                                            "format": "mp4",
                                            "url": format!("{origin}{mp4_path}"),
                                            "height": 720,
                                            "size": 8
                                        }
                                    },
                                    {
                                        "resolution": "low",
                                        "accessable": true,
                                        "trans_status": "success",
                                        "video_info": {
                                            "format": "mp4",
                                            "url": format!("{origin}/wrong-res.mp4"),
                                            "height": 360,
                                            "size": 8
                                        }
                                    }
                                ]
                            }
                        }),
                    )
                }
                "/expired.mp4" => MockResponse { status: 403, headers: vec![], body: vec![] },
                "/refreshed.mp4" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-3/8".into())],
                    body: b"mp4!".to_vec(),
                },
                _ => MockResponse { status: 404, headers: vec![], body: vec![] },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();

        let opened = core
            .call("preview.open", json!({"fid": "v1", "name": "clip.mp4", "quality": "high"}))
            .await
            .unwrap();
        assert_eq!(opened["source"], "direct");
        let ticket = opened["ticket"].as_str().unwrap();

        let part = core.preview_part(ticket, Some("bytes=0-3"), false).await;
        assert_eq!(part.status, 206);
        assert_eq!(part.bytes, b"mp4!");
        assert_eq!(play_hits.load(Ordering::SeqCst), 2);
        assert_eq!(download_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn g22_secret_inline_text_preview_respects_lock_and_privacy_space_disable() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::mpsc;

        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let arrived_tx = Mutex::new(Some(arrived_tx));
        let release_rx = Mutex::new(release_rx);
        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            if path == "/1/clouddrive/file/download" {
                MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": [{"fid": "sec1", "file_name": "secret.txt", "size": 5, "download_url": format!("{origin}/secret-body")}]
                    }),
                )
            } else if path == "/secret-body" {
                if let Some(tx) = arrived_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                let _ = release_rx.lock().unwrap().recv_timeout(Duration::from_secs(5));
                MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"hello".to_vec(),
                }
            } else {
                MockResponse { status: 404, headers: vec![], body: vec![] }
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"textPreview": true, "privacySpace": true}))
            .unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();
        let gen = core.session_generation();
        core.set_secret_token(gen, "secret-tok".into()).unwrap();

        let core_bg = core.clone();
        let task = tokio::spawn(async move {
            core_bg
                .call("preview.open", json!({"fid": "sec1", "name": "secret.txt", "secret": true}))
                .await
        });
        tokio::task::spawn_blocking(move || arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap())
            .await
            .unwrap();
        // Lock privacy space while fetch_part is in-flight
        core.clear_secret_token();
        let _ = release_tx.send(());
        let err = task.await.unwrap().unwrap_err();
        assert_eq!(err.code, "SECRET_LOCKED");

        // Also verify disabling PrivacySpace rejects secret preview with FEATURE_DISABLED
        core.set_secret_token(gen, "secret-tok-2".into()).unwrap();
        core.apply_feature_settings(json!({"privacySpace": false}))
            .await
            .unwrap();
        let err2 = core
            .call("preview.open", json!({"fid": "sec1", "name": "secret.txt", "secret": true}))
            .await
            .unwrap_err();
        assert_eq!(err2.code, "FEATURE_DISABLED");
    }

    #[test]
    fn video_format_allowlist_and_stream_normalization_and_byterange_hls() {
        // Expanded video allowlist for cloud HLS transcoding
        for ext in ["avi", "flv", "ts", "wmv", "rmvb", "3gp", "m2ts", "mpg", "mpeg"] {
            let name = format!("clip.{ext}");
            assert!(
                matches!(format(&name), Some((Feature::Media, "video/mp4"))),
                "ext={ext}"
            );
            assert!(!is_native_video(&name), "{ext} must not trigger direct-download fallback");
        }
        for ext in ["mp4", "m4v", "mov", "webm"] {
            assert!(is_native_video(&format!("clip.{ext}")));
        }

        // Case-insensitive format normalization + fmp4/fmp4_av m3u8 detection + size fallback
        let hls_upper = json!({
            "resolution": "high",
            "accessable": true,
            "trans_status": "success",
            "video_info": { "format": "HLS", "url": "http://cdn.alicdn.com/v/index.m3u8" }
        });
        let (u, is_hls, sz) = playable_stream(&hls_upper).expect("HLS uppercase");
        assert!(is_hls);
        assert_eq!(sz, 0);
        assert_eq!(u.as_str(), "https://cdn.alicdn.com/v/index.m3u8");

        let fmp4_m3u8 = json!({
            "resolution": "super",
            "accessable": true,
            "trans_status": "success",
            "video_info": { "format": "FMP4_AV", "url": "https://edge.alikunlun.com/p/stream.m3u8?auth=1" }
        });
        let (_, is_hls2, _) = playable_stream(&fmp4_m3u8).expect("fmp4_av m3u8");
        assert!(is_hls2);

        let fmp4_direct_no_size = json!({
            "resolution": "high",
            "accessable": true,
            "trans_status": "success",
            "video_info": { "format": "fmp4", "url": "https://cdn.alicdn.com/v/direct.mp4", "size": 0 }
        });
        // Transcoded resolutions must NEVER blindly substitute source `fallback_size`.
        assert!(playable_stream_with(&fmp4_direct_no_size, None, validated_url).is_none());
        assert!(playable_stream_with(&fmp4_direct_no_size, Some(2048), validated_url).is_none());
        let origin_direct_no_size = json!({
            "resolution": "origin",
            "accessable": true,
            "trans_status": "success",
            "video_info": { "format": "fmp4", "url": "https://cdn.alicdn.com/v/origin.mp4", "size": 0 }
        });
        let (_, is_hls3, sz3) =
            playable_stream_with(&origin_direct_no_size, Some(2048), validated_url)
                .expect("origin direct may reuse source fallback size");
        assert!(!is_hls3);
        assert_eq!(sz3, 2048);

        // choices_with distinguishes missing video_info.url vs unsupported format
        let opts = choices(&json!({
            "video_list": [
                {"resolution": "high", "accessable": true, "trans_status": "success", "video_info": null},
                {"resolution": "low", "accessable": true, "trans_status": "success", "video_info": {"format": "flv", "url": "https://a.quark.cn/x.flv"}}
            ]
        }));
        assert_eq!(opts[0]["reason"], "当前画质暂不可用");
        assert_eq!(opts[1]["reason"], "格式暂不支持");

        // Standard fMP4 HLS with BYTERANGE in MAP and offset-less continuation segments:
        // rewritten manifest must strip BYTERANGE so distinct local URIs remain RFC 8216 valid.
        let base = Url::parse("https://cdn.alicdn.com/vod/play.m3u8").unwrap();
        let manifest_src = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MAP:URI=\"media.mp4?sig=secret\",BYTERANGE=\"720@0\"\n#EXTINF:5.0,\n#EXT-X-BYTERANGE:1000\nmedia.mp4?sig=secret\n#EXTINF:4.5,\n#EXT-X-BYTERANGE:500\nmedia.mp4?sig=secret\n#EXT-X-ENDLIST\n";
        let hls = playlist(&base, manifest_src).expect("fmp4 byterange playlist with map continuation");
        let local = String::from_utf8(hls.local).unwrap();
        assert!(local.contains("#EXT-X-MAP:URI=\"0\"\n"));
        assert!(local.contains("#EXTINF:5,\n1\n"));
        assert!(local.contains("#EXTINF:4.5,\n2\n"));
        assert!(!local.contains("BYTERANGE"), "rewritten local manifest must strip BYTERANGE: {local}");
        assert!(!local.contains("secret") && !local.contains("alicdn.com"));
        assert_eq!(hls.parts[0].byte_range, Some((0, 719)));
        assert_eq!(hls.parts[1].byte_range, Some((720, 1719)));
        assert_eq!(hls.parts[2].byte_range, Some((1720, 2219)));

        // Offset-less BYTERANGE across a different URI must be rejected.
        let cross_uri_src = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"720@0\"\n#EXTINF:5.0,\n#EXT-X-BYTERANGE:1000\nother.mp4\n#EXT-X-ENDLIST\n";
        assert!(playlist(&base, cross_uri_src).is_err());
    }

    #[tokio::test]
    async fn v2_play_21002_retries_web_origin_and_serves_byterange_hls() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::atomic::{AtomicUsize, Ordering};

        let pc_bodies = Arc::new(Mutex::new(Vec::<Value>::new()));
        let web_hits = Arc::new(AtomicUsize::new(0));
        let pc_bodies_bg = pc_bodies.clone();
        let web_hits_bg = web_hits.clone();
        let web_origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let web_origin_bg = web_origin_holder.clone();

        let web_srv = MockHttpServer::spawn(move |req| {
            let origin = web_origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => {
                    web_hits_bg.fetch_add(1, Ordering::SeqCst);
                    MockResponse::json(
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "video_list": [{
                                    "resolution": "high",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "fmp4",
                                        "url": format!("{origin}/vod/index.m3u8"),
                                        "height": 720
                                    }
                                }]
                            }
                        }),
                    )
                }
                "/vod/index.m3u8" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: format!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXT-X-MAP:URI=\"{origin}/vod/all.mp4\",BYTERANGE=\"4@0\"\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\n{origin}/vod/all.mp4\n#EXT-X-ENDLIST\n"
                    )
                    .into_bytes(),
                },
                "/vod/all.mp4" => {
                    let range_hdr = req
                        .headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                        .map(|(_, v)| v.as_str())
                        .unwrap_or("");
                    if range_hdr == "bytes=0-3" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 0-3/8".into())],
                            body: b"INIT".to_vec(),
                        }
                    } else if range_hdr == "bytes=4-7" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 4-7/8".into())],
                            body: b"MOOF".to_vec(),
                        }
                    } else {
                        MockResponse { status: 400, headers: vec![], body: vec![] }
                    }
                }
                _ => MockResponse { status: 404, headers: vec![], body: vec![] },
            }
        });
        *web_origin_holder.lock().unwrap() = web_srv.origin.clone();

        let pc_srv = MockHttpServer::spawn(move |req| {
            if req.target.starts_with("/1/clouddrive/file/v2/play") {
                if let Ok(v) = serde_json::from_str::<Value>(&req.body) {
                    pc_bodies_bg.lock().unwrap().push(v);
                }
                return MockResponse::json(400, json!({"status": 400, "code": 21002, "message": "transcoding"}));
            }
            MockResponse { status: 404, headers: vec![], body: vec![] }
        });

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origins(
            dir.path(),
            pc_srv.origin.clone(),
            web_srv.origin.clone(),
        )
        .unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();

        let opened = core
            .call("preview.open", json!({"fid": "v21002", "name": "movie.mp4"}))
            .await
            .unwrap();
        assert_eq!(opened["source"], "hls");
        assert_eq!(web_hits.load(Ordering::SeqCst), 1);

        let sent_body = pc_bodies.lock().unwrap()[0].clone();
        assert_eq!(sent_body["resolutions"], "low,normal,high,super,2k,4k");
        assert_eq!(sent_body["supports"], "fmp4,m3u8");

        let ticket = opened["ticket"].as_str().unwrap();
        let manifest_part = core
            .preview_part(&format!("{ticket}/play.m3u8"), None, false)
            .await;
        assert_eq!(manifest_part.status, 200);
        let manifest_text = String::from_utf8(manifest_part.bytes).unwrap();
        assert!(!manifest_text.contains("BYTERANGE"), "manifest={manifest_text}");

        // Normal player requests without Range receive 200 OK with exact upstream byte_range.
        let init_part = core
            .preview_part(&format!("{ticket}/0"), None, false)
            .await;
        assert_eq!(init_part.status, 200);
        assert_eq!(init_part.bytes, b"INIT");
        let seg_part = core
            .preview_part(&format!("{ticket}/1"), None, false)
            .await;
        assert_eq!(seg_part.status, 200);
        assert_eq!(seg_part.bytes, b"MOOF");

        // Sub-range within the segment slices locally relative to 0..body.len().
        let seg_slice = core
            .preview_part(&format!("{ticket}/1"), Some("bytes=1-2"), false)
            .await;
        assert_eq!(seg_slice.status, 206);
        assert_eq!(seg_slice.content_range.as_deref(), Some("bytes 1-2/4"));
        assert_eq!(seg_slice.bytes, b"OO");

        // Client Range header must NEVER escape part.byte_range (returns 416).
        let escaped = core
            .preview_part(&format!("{ticket}/1"), Some("bytes=4-7"), false)
            .await;
        assert_eq!(escaped.status, 416);
        assert_eq!(escaped.content_range.as_deref(), Some("bytes */4"));
    }

    #[tokio::test]
    async fn issue14_start_video_falls_back_to_direct_download_for_native_video_only() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::atomic::{AtomicU8, Ordering};

        let mode = Arc::new(AtomicU8::new(0)); // 0=empty video_list, 1=21002 error
        let mode_bg = mode.clone();
        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => {
                    if mode_bg.load(Ordering::SeqCst) == 0 {
                        MockResponse::json(200, json!({"code": 0, "data": {"video_list": []}}))
                    } else {
                        MockResponse::json(400, json!({"status": 400, "code": 21002}))
                    }
                }
                "/1/clouddrive/file/download" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": [{"fid": "v14", "download_url": format!("{origin}/raw.mp4"), "size": 6}]
                    }),
                ),
                "/raw.mp4" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                    body: b"MP4RAW".to_vec(),
                },
                _ => MockResponse { status: 404, headers: vec![], body: vec![] },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();

        // Mode 0: zero playable streams on native .mp4 -> direct download fallback
        mode.store(0, Ordering::SeqCst);
        let res_mp4 = core
            .call("preview.open", json!({"fid": "v14", "name": "clip.mp4"}))
            .await
            .unwrap();
        assert_eq!(res_mp4["source"], "direct");
        assert_eq!(res_mp4["size"], 6);
        let part = core
            .preview_part(res_mp4["ticket"].as_str().unwrap(), Some("bytes=0-5"), false)
            .await;
        assert_eq!(part.status, 206);
        assert_eq!(part.bytes, b"MP4RAW");

        // Mode 0: zero playable streams on non-native .avi -> unavailable (no direct fallback)
        let res_avi = core
            .call("preview.open", json!({"fid": "v14", "name": "legacy.avi"}))
            .await
            .unwrap();
        assert_eq!(res_avi["unavailable"], true);

        // Mode 1: v2/play fails with 21002 on native .mov -> direct download fallback maps MIME to video/mp4
        mode.store(1, Ordering::SeqCst);
        let res_mov = core
            .call("preview.open", json!({"fid": "v14", "name": "clip.mov"}))
            .await
            .unwrap();
        assert_eq!(res_mov["source"], "direct");
        assert_eq!(res_mov["mime"], "video/mp4");
        let mov_part = core
            .preview_part(res_mov["ticket"].as_str().unwrap(), Some("bytes=0-5"), false)
            .await;
        assert_eq!(mov_part.status, 206);
        assert_eq!(mov_part.mime, "video/mp4");
    }

    #[tokio::test]
    async fn aud07_preview_redirects_probed_transcoded_mp4_hls_fallback_and_secret_guard() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::atomic::{AtomicU8, Ordering};

        let mode = Arc::new(AtomicU8::new(0));
        let mode_bg = mode.clone();
        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            let range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => match mode_bg.load(Ordering::SeqCst) {
                    0 => {
                        // Transcoded direct MP4 with missing size -> probed via Range: bytes=0-0 + 302 redirect
                        MockResponse::json(
                            200,
                            json!({
                                "code": 0,
                                "data": {
                                    "size": 999999,
                                    "video_list": [{
                                        "resolution": "high",
                                        "accessable": true,
                                        "trans_status": "success",
                                        "video_info": {
                                            "format": "mp4",
                                            "url": format!("{origin}/redir-mp4"),
                                            "height": 720,
                                            "size": 0
                                        }
                                    }]
                                }
                            }),
                        )
                    }
                    1 => {
                        // Broken HLS manifest + working direct MP4 sibling for same resolution
                        MockResponse::json(
                            200,
                            json!({
                                "code": 0,
                                "data": {
                                    "video_list": [
                                        {
                                            "resolution": "high",
                                            "accessable": true,
                                            "trans_status": "success",
                                            "video_info": {
                                                "format": "m3u8",
                                                "url": format!("{origin}/broken.m3u8"),
                                                "height": 720
                                            }
                                        },
                                        {
                                            "resolution": "high",
                                            "accessable": true,
                                            "trans_status": "success",
                                            "video_info": {
                                                "format": "mp4",
                                                "url": format!("{origin}/sibling.mp4"),
                                                "height": 720,
                                                "size": 6
                                            }
                                        }
                                    ]
                                }
                            }),
                        )
                    }
                    2 => {
                        // Broken HLS manifest with no sibling -> native video falls back to direct download
                        MockResponse::json(
                            200,
                            json!({
                                "code": 0,
                                "data": {
                                    "video_list": [{
                                        "resolution": "high",
                                        "accessable": true,
                                        "trans_status": "success",
                                        "video_info": {
                                            "format": "m3u8",
                                            "url": format!("{origin}/broken.m3u8"),
                                            "height": 720
                                        }
                                    }]
                                }
                            }),
                        )
                    }
                    _ => MockResponse::json(
                        200,
                        json!({
                            "code": 0,
                            "data": {
                                "video_list": [{
                                    "resolution": "high",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/redir-hls"),
                                        "height": 720
                                    }
                                }]
                            }
                        }),
                    ),
                },
                "/1/clouddrive/file/download" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": [{"fid": "v7", "download_url": format!("{origin}/raw-dl.mp4"), "size": 6}]
                    }),
                ),
                "/redir-mp4" => MockResponse {
                    status: 302,
                    headers: vec![("Location".into(), "/edge-mp4".into())],
                    body: vec![],
                },
                "/edge-mp4" => {
                    if range_hdr == "bytes=0-0" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 0-0/6".into())],
                            body: b"T".to_vec(),
                        }
                    } else if range_hdr == "bytes=0-5" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                            body: b"TRANSC".to_vec(),
                        }
                    } else {
                        MockResponse { status: 400, headers: vec![], body: vec![] }
                    }
                }
                "/broken.m3u8" => MockResponse {
                    status: 500,
                    headers: vec![],
                    body: b"upstream error".to_vec(),
                },
                "/sibling.mp4" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                    body: b"SIBMP4".to_vec(),
                },
                "/raw-dl.mp4" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                    body: b"FALLBK".to_vec(),
                },
                "/redir-hls" => MockResponse {
                    status: 302,
                    headers: vec![("Location".into(), "/real.m3u8".into())],
                    body: vec![],
                },
                "/redir-evil" => MockResponse {
                    status: 302,
                    headers: vec![("Location".into(), "https://evil.example/steal.ts".into())],
                    body: vec![],
                },
                "/redir-loop" => MockResponse {
                    status: 302,
                    headers: vec![("Location".into(), "/redir-loop".into())],
                    body: vec![],
                },
                "/real.m3u8" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{origin}/seg0.ts\n#EXTINF:4,\n{origin}/redir-evil\n#EXTINF:4,\n{origin}/redir-loop\n#EXT-X-ENDLIST\n")
                        .into_bytes(),
                },
                "/seg0.ts" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: vec![0x47, 0x00, 0x01, 0x02],
                },
                _ => MockResponse { status: 404, headers: vec![], body: vec![] },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true, "privacySpace": true}))
            .unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();

        // 1. Transcoded MP4 without video_info.size probes exact upstream size (6, NOT source 999999) across 302 redirect.
        mode.store(0, Ordering::SeqCst);
        let res0 = core
            .call("preview.open", json!({"fid": "v7", "name": "clip.mp4", "size": 999999}))
            .await
            .unwrap();
        assert_eq!(res0["source"], "direct");
        assert_eq!(res0["size"], 6);
        let p0 = core
            .preview_part(res0["ticket"].as_str().unwrap(), Some("bytes=0-5"), false)
            .await;
        assert_eq!(p0.status, 206);
        assert_eq!(p0.bytes, b"TRANSC");

        // 2. Broken HLS manifest falls back to sibling direct MP4 stream for the same resolution.
        mode.store(1, Ordering::SeqCst);
        let res1 = core
            .call("preview.open", json!({"fid": "v7", "name": "clip.mkv"}))
            .await
            .unwrap();
        assert_eq!(res1["source"], "direct");
        let p1 = core
            .preview_part(res1["ticket"].as_str().unwrap(), Some("bytes=0-5"), false)
            .await;
        assert_eq!(p1.status, 206);
        assert_eq!(p1.bytes, b"SIBMP4");

        // 3. Broken HLS manifest with no sibling falls back to direct download for native video.
        mode.store(2, Ordering::SeqCst);
        let res2 = core
            .call("preview.open", json!({"fid": "v7", "name": "clip.mp4"}))
            .await
            .unwrap();
        assert_eq!(res2["source"], "direct");
        assert_eq!(res2["quality"], "origin");
        let p2 = core
            .preview_part(res2["ticket"].as_str().unwrap(), Some("bytes=0-5"), false)
            .await;
        assert_eq!(p2.status, 206);
        assert_eq!(p2.bytes, b"FALLBK");

        // 4. HLS over 302 redirect works AND secret grant is blocked if secret_token is missing or PrivacySpace disabled.
        mode.store(3, Ordering::SeqCst);
        let gen = core.session_generation();
        core.set_secret_token(gen, "sec-tok".into()).unwrap();
        let res3 = core
            .call("preview.open", json!({"fid": "v7", "name": "clip.mp4", "secret": true}))
            .await
            .unwrap();
        let sec_ticket = res3["ticket"].as_str().unwrap();
        let seg_ok = core
            .preview_part(&format!("{sec_ticket}/0"), None, false)
            .await;
        assert_eq!(seg_ok.status, 200);
        assert_eq!(seg_ok.mime, "video/mp2t");

        // Untrusted redirect target and >4 hop redirect loops must both fail with 502.
        let evil_seg = core
            .preview_part(&format!("{sec_ticket}/1"), None, false)
            .await;
        assert_eq!(evil_seg.status, 502);
        let loop_seg = core
            .preview_part(&format!("{sec_ticket}/2"), None, false)
            .await;
        assert_eq!(loop_seg.status, 502);

        // Drop secret_token directly (simulating race before grant eviction): preview_part must reject with 410.
        core.lock_state().secret_token = None;
        let seg_locked = core
            .preview_part(&format!("{sec_ticket}/0"), None, false)
            .await;
        assert_eq!(seg_locked.status, 410);

        // Restore secret_token but disable PrivacySpace directly in settings doc: preview_part must reject with 410.
        core.set_secret_token(gen, "sec-tok-2".into()).unwrap();
        core.lock_state().document["settings"]["privacySpace"] = json!(false);
        let seg_disabled = core
            .preview_part(&format!("{sec_ticket}/0"), None, false)
            .await;
        assert_eq!(seg_disabled.status, 410);
    }

    #[tokio::test]
    async fn aud08_requested_quality_fallback_vs_explicit_disabled_quality() {
        use crate::tests::{MockHttpServer, MockResponse};

        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();
        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "video_list": [
                                {
                                    "resolution": "4k",
                                    "member_right": "svip",
                                    "accessable": false,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/4k.m3u8"),
                                        "height": 2160
                                    }
                                },
                                {
                                    "resolution": "high",
                                    "member_right": "normal",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/high.m3u8"),
                                        "height": 720
                                    }
                                }
                            ]
                        }
                    }),
                ),
                "/high.m3u8" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: format!("#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXTINF:4,\n{origin}/s.ts\n#EXT-X-ENDLIST\n")
                        .into_bytes(),
                },
                _ => MockResponse { status: 404, headers: vec![], body: vec![] },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}])).unwrap();

        // 1. Explicit selection of a disabled/locked quality present in `options` -> unavailable: true
        let locked = core
            .call("preview.open", json!({"fid": "v8", "name": "ep2.mp4", "quality": "4k"}))
            .await
            .unwrap();
        assert_eq!(locked["unavailable"], true);

        // 2. Requesting `"origin"` (e.g. reload after direct-download fallback) when absent from options -> falls back to best enabled ("high")
        let from_origin = core
            .call("preview.open", json!({"fid": "v8", "name": "ep2.mp4", "quality": "origin"}))
            .await
            .unwrap();
        assert_eq!(from_origin["source"], "hls");
        assert_eq!(from_origin["quality"], "high");

        // 3. Requesting `"super"` (e.g. continuous play from episode 1) when absent from options -> falls back to best enabled ("high")
        let from_super = core
            .call("preview.open", json!({"fid": "v8", "name": "ep2.mp4", "quality": "super"}))
            .await
            .unwrap();
        assert_eq!(from_super["source"], "hls");
        assert_eq!(from_super["quality"], "high");
    }

    #[tokio::test]
    async fn m1_redirect_resolves_relative_parent_and_ext_x_map_segments() {
        use crate::tests::{MockHttpServer, MockResponse};

        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();
        let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = seen_paths.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("").to_owned();
            seen_bg.lock().unwrap().push(path.clone());
            match path.as_str() {
                "/1/clouddrive/file/v2/play" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "video_list": [{
                                "resolution": "high",
                                "accessable": true,
                                "trans_status": "success",
                                "video_info": {
                                    "format": "m3u8",
                                    "url": format!("{origin}/v.m3u8"),
                                    "height": 720
                                }
                            }]
                        }
                    }),
                ),
                "/v.m3u8" => MockResponse {
                    status: 302,
                    headers: vec![("Location".into(), "/edge/chunk/index.m3u8".into())],
                    body: vec![],
                },
                "/edge/chunk/index.m3u8" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:5,\nseg.ts\n#EXTINF:5,\n../common/seg2.ts\n#EXT-X-ENDLIST\n"
                        .to_vec(),
                },
                "/edge/chunk/init.mp4" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"INIT".to_vec(),
                },
                "/edge/chunk/seg.ts" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"GOOD".to_vec(),
                },
                "/edge/common/seg2.ts" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"UP2!".to_vec(),
                },
                _ => MockResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(
            json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}]),
        )
        .unwrap();

        let opened = core
            .call("preview.open", json!({"fid": "m1", "name": "demo.mkv"}))
            .await
            .unwrap();
        assert_eq!(opened["source"], "hls");
        assert_eq!(opened["quality"], "high");
        let ticket = opened["ticket"].as_str().unwrap();

        let init_part = core
            .preview_part(&format!("{ticket}/0"), None, false)
            .await;
        assert_eq!(init_part.status, 200);
        assert_eq!(init_part.bytes, b"INIT");

        let seg1 = core
            .preview_part(&format!("{ticket}/1"), None, false)
            .await;
        assert_eq!(seg1.status, 200);
        assert_eq!(seg1.bytes, b"GOOD");

        let seg2 = core
            .preview_part(&format!("{ticket}/2"), None, false)
            .await;
        assert_eq!(seg2.status, 200);
        assert_eq!(seg2.bytes, b"UP2!");

        let log = seen_paths.lock().unwrap();
        assert!(!log.iter().any(|p| p == "/seg.ts" || p == "/init.mp4"));
    }

    #[tokio::test]
    async fn m2_hls_error_probes_sibling_unknown_size_mp4_and_working_hls_skips_probe() {
        use crate::tests::{MockHttpServer, MockResponse};
        use std::sync::atomic::{AtomicBool, Ordering};

        let hls_fails = Arc::new(AtomicBool::new(true));
        let hls_fails_bg = hls_fails.clone();
        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();
        let mp4_requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let mp4_req_bg = mp4_requests.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            let range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "size": 999999,
                            "video_list": [
                                {
                                    "resolution": "high",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/v.m3u8"),
                                        "height": 720,
                                        "size": 0
                                    }
                                },
                                {
                                    "resolution": "high",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "mp4",
                                        "url": format!("{origin}/copy.mp4"),
                                        "height": 720,
                                        "size": 0
                                    }
                                }
                            ]
                        }
                    }),
                ),
                "/v.m3u8" => {
                    if hls_fails_bg.load(Ordering::SeqCst) {
                        MockResponse {
                            status: 503,
                            headers: vec![],
                            body: vec![],
                        }
                    } else {
                        MockResponse {
                            status: 200,
                            headers: vec![],
                            body: b"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5,\nseg.ts\n#EXT-X-ENDLIST\n"
                                .to_vec(),
                        }
                    }
                }
                "/seg.ts" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"HLS!".to_vec(),
                },
                "/copy.mp4" => {
                    mp4_req_bg.lock().unwrap().push(range_hdr.to_owned());
                    if range_hdr == "bytes=0-0" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 0-0/6".into())],
                            body: b"T".to_vec(),
                        }
                    } else if range_hdr == "bytes=0-5" {
                        MockResponse {
                            status: 206,
                            headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                            body: b"TRANSC".to_vec(),
                        }
                    } else {
                        MockResponse {
                            status: 400,
                            headers: vec![],
                            body: vec![],
                        }
                    }
                }
                _ => MockResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(
            json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}]),
        )
        .unwrap();

        // 1. When HLS returns 503, sibling size=0 MP4 is probed via bytes=0-0 and served cleanly.
        hls_fails.store(true, Ordering::SeqCst);
        let fallback = core
            .call("preview.open", json!({"fid": "m2", "name": "demo.mkv"}))
            .await
            .unwrap();
        assert_eq!(fallback["source"], "direct");
        assert_eq!(fallback["quality"], "high");
        assert_eq!(fallback["size"], 6);
        let part = core
            .preview_part(fallback["ticket"].as_str().unwrap(), None, false)
            .await;
        assert_eq!(part.status, 200);
        assert_eq!(part.bytes, b"TRANSC");
        assert_eq!(
            *mp4_requests.lock().unwrap(),
            vec!["bytes=0-0".to_owned(), "bytes=0-5".to_owned()]
        );

        // 2. Control: when HLS succeeds, ZERO extra probe requests are sent to sibling MP4.
        mp4_requests.lock().unwrap().clear();
        hls_fails.store(false, Ordering::SeqCst);
        let hls_ok = core
            .call("preview.open", json!({"fid": "m2", "name": "demo.mkv"}))
            .await
            .unwrap();
        assert_eq!(hls_ok["source"], "hls");
        assert_eq!(hls_ok["quality"], "high");
        assert!(mp4_requests.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn m3_hls_byterange_validates_206_content_range_and_length_and_slices_200() {
        use crate::tests::{MockHttpServer, MockResponse};

        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            let range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "video_list": [{
                                "resolution": "high",
                                "accessable": true,
                                "trans_status": "success",
                                "video_info": {
                                    "format": "m3u8",
                                    "url": format!("{origin}/v.m3u8"),
                                    "height": 720
                                }
                            }]
                        }
                    }),
                ),
                "/v.m3u8" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nwrong-range.mp4\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nshort-body.mp4\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nmissing-cr.mp4\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nexact-206.mp4\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nfull-200.mp4\n#EXTINF:5,\n#EXT-X-BYTERANGE:4@4\nshort-200.mp4\n#EXT-X-ENDLIST\n"
                        .to_vec(),
                },
                "/wrong-range.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-3/8".into())],
                    body: b"MISS".to_vec(),
                },
                "/short-body.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 4-7/8".into())],
                    body: b"GO".to_vec(),
                },
                "/missing-cr.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 206,
                    headers: vec![],
                    body: b"GOOD".to_vec(),
                },
                "/exact-206.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 4-7/8".into())],
                    body: b"GOOD".to_vec(),
                },
                "/full-200.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"0123GOOD".to_vec(),
                },
                "/short-200.mp4" if range_hdr == "bytes=4-7" => MockResponse {
                    status: 200,
                    headers: vec![],
                    body: b"0123GO".to_vec(),
                },
                _ => MockResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(
            json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}]),
        )
        .unwrap();

        let opened = core
            .call("preview.open", json!({"fid": "m3", "name": "demo.mkv"}))
            .await
            .unwrap();
        let ticket = opened["ticket"].as_str().unwrap();

        // Wrong Content-Range (0-3/8 for 4-7) -> 502
        assert_eq!(
            core.preview_part(&format!("{ticket}/0"), None, false).await.status,
            502
        );
        // Truncated 206 body (2 bytes for 4-byte range) -> 502
        assert_eq!(
            core.preview_part(&format!("{ticket}/1"), None, false).await.status,
            502
        );
        // Missing Content-Range on 206 -> 502
        assert_eq!(
            core.preview_part(&format!("{ticket}/2"), None, false).await.status,
            502
        );
        // Exact 206 -> 200 GOOD
        let ok_206 = core.preview_part(&format!("{ticket}/3"), None, false).await;
        assert_eq!(ok_206.status, 200);
        assert_eq!(ok_206.bytes, b"GOOD");
        // Full 200 body sliced -> 200 GOOD
        let ok_200 = core.preview_part(&format!("{ticket}/4"), None, false).await;
        assert_eq!(ok_200.status, 200);
        assert_eq!(ok_200.bytes, b"GOOD");
        // Short 200 body -> 502
        assert_eq!(
            core.preview_part(&format!("{ticket}/5"), None, false).await.status,
            502
        );
    }

    #[tokio::test]
    async fn m4_auto_mode_falls_back_to_lower_quality_while_explicit_locked_stays_rejected() {
        use crate::tests::{MockHttpServer, MockResponse};

        let origin_holder: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
        let origin_bg = origin_holder.clone();

        let srv = MockHttpServer::spawn(move |req| {
            let origin = origin_bg.lock().unwrap().clone();
            let path = req.target.split('?').next().unwrap_or("");
            let range_hdr = req
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("range"))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            match path {
                "/1/clouddrive/file/v2/play" => MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {
                            "video_list": [
                                {
                                    "resolution": "4k",
                                    "member_right": "svip",
                                    "accessable": false,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/4k.m3u8"),
                                        "height": 2160
                                    }
                                },
                                {
                                    "resolution": "high",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "m3u8",
                                        "url": format!("{origin}/720.m3u8"),
                                        "height": 720
                                    }
                                },
                                {
                                    "resolution": "normal",
                                    "accessable": true,
                                    "trans_status": "success",
                                    "video_info": {
                                        "format": "mp4",
                                        "url": format!("{origin}/480.mp4"),
                                        "height": 480,
                                        "size": 6
                                    }
                                }
                            ]
                        }
                    }),
                ),
                "/720.m3u8" => MockResponse {
                    status: 503,
                    headers: vec![],
                    body: vec![],
                },
                "/480.mp4" if range_hdr == "bytes=0-5" => MockResponse {
                    status: 206,
                    headers: vec![("Content-Range".into(), "bytes 0-5/6".into())],
                    body: b"TRANSC".to_vec(),
                },
                _ => MockResponse {
                    status: 404,
                    headers: vec![],
                    body: vec![],
                },
            }
        });
        *origin_holder.lock().unwrap() = srv.origin.clone();

        let dir = tempfile::tempdir().unwrap();
        let core = Core::open_with_api_origin(dir.path(), srv.origin.clone()).unwrap();
        core.set_settings(json!({"mediaPlayback": true})).unwrap();
        core.replace_cookies(
            json!([{"name": "__pus", "value": "tok", "domain": "quark.cn", "path": "/"}]),
        )
        .unwrap();

        // 1. Auto mode: 720p HLS returns 503 -> falls back cleanly to working 480p MP4.
        let auto_res = core
            .call("preview.open", json!({"fid": "m4", "name": "demo.mkv"}))
            .await
            .unwrap();
        assert_eq!(auto_res["source"], "direct");
        assert_eq!(auto_res["quality"], "normal");
        let part = core
            .preview_part(auto_res["ticket"].as_str().unwrap(), None, false)
            .await;
        assert_eq!(part.status, 200);
        assert_eq!(part.bytes, b"TRANSC");

        // 2. Explicit inaccessible VIP quality stays rejected.
        let locked = core
            .call(
                "preview.open",
                json!({"fid": "m4", "name": "demo.mkv", "quality": "4k"}),
            )
            .await
            .unwrap();
        assert_eq!(locked["unavailable"], true);

        // 3. Explicit selection of failing quality does not silently switch to a different tier.
        let explicit_failed = core
            .call(
                "preview.open",
                json!({"fid": "m4", "name": "demo.mkv", "quality": "high"}),
            )
            .await
            .unwrap_err();
        assert_eq!(explicit_failed.code, "PREVIEW");
    }
}
