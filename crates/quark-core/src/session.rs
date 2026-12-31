use crate::{Error, Result};
use cookie::Cookie;
use serde_json::{json, Value};
use std::path::{Component, Path, PathBuf};

pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
fn millis(value: &Value) -> Option<i64> {
    let n = value
        .as_f64()
        .or_else(|| value.as_str().and_then(|s| s.parse().ok()))?;
    if !n.is_finite() {
        return None;
    }
    if n <= 0.0 {
        // Explicit non-positive expiry (e.g. epoch 0 or negative timestamp) represents
        // an already-expired cookie, never an eternal session cookie.
        return Some(0);
    }
    Some(if n < 1e11 {
        (n * 1000.0).round() as i64
    } else {
        n.round() as i64
    })
}
fn trusted_domain(domain: &str) -> bool {
    domain.is_empty() || domain == "quark.cn" || domain.ends_with(".quark.cn")
}
fn trusted_cookie_target_host(host: &str) -> bool {
    host == "quark.cn"
        || host.ends_with(".quark.cn")
        || host == "uc.cn"
        || host.ends_with(".uc.cn")
}
fn is_quark_api_host(host: &str) -> bool {
    host == "drive-pc.quark.cn"
        || host == "drive.quark.cn"
        || host == "drive-m.quark.cn"
        || host == "drive-social-api.quark.cn"
        || host.ends_with(".drive.quark.cn")
        || host.ends_with(".pds.quark.cn")
}
fn is_rotated_api_auth_cookie(name: &str) -> bool {
    matches!(
        name,
        "__puus"
            | "__pus"
            | "__kp"
            | "__kps"
            | "__ktd"
            | "__uid"
            | "ctoken"
            | "_UP_A4A_11_"
            | "_UP_D_"
            | "_UP_F7E_8D_"
    )
}
fn cookie_valid(name: &str, value: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
        && value
            .bytes()
            .all(|b| matches!(b, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}
fn path_matches(request: &str, cookie: &str) -> bool {
    request == cookie
        || (request.starts_with(cookie)
            && (cookie.ends_with('/') || request.as_bytes().get(cookie.len()) == Some(&b'/')))
}
fn cookie_identity(a: &Value, b: &Value) -> bool {
    a["name"] == b["name"] && a["domain"] == b["domain"] && a["path"] == b["path"]
}
pub(crate) fn cookie_header(doc: &Value) -> String {
    cookie_header_for_path(doc, "/1/clouddrive/")
}
pub(crate) fn cookie_header_for_path(doc: &Value, request_path: &str) -> String {
    cookie_header_matching(doc, "drive-pc.quark.cn", request_path)
}
pub(crate) fn cookie_header_for_host_and_path(
    doc: &Value,
    request_host: &str,
    request_path: &str,
) -> String {
    let host = request_host
        .trim()
        .trim_start_matches('.')
        .to_ascii_lowercase();
    if !trusted_cookie_target_host(&host) {
        return String::new();
    }
    cookie_header_matching_for_url(doc, &host, request_path)
}
pub(crate) fn cookie_header_for_url(doc: &Value, url: &reqwest::Url) -> String {
    let Some(host) = url.host_str() else {
        return String::new();
    };
    let host = host.to_ascii_lowercase();
    if url.scheme() != "https"
        || !trusted_cookie_target_host(&host)
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return String::new();
    }
    cookie_header_matching_for_url(doc, &host, url.path())
}
fn cookie_domain_and_path_match(c: &Value, request_host: &str, request_path: &str) -> bool {
    let domain = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
    // Missing-domain legacy/import records are API-host-only. Browser
    // hostOnly records never cross to sibling CDN or login hosts.
    let domain_matches = if domain.is_empty() {
        request_host == "drive-pc.quark.cn"
    } else if c["hostOnly"] == true {
        request_host == domain
    } else {
        request_host == domain
            || request_host
                .strip_suffix(domain)
                .is_some_and(|prefix| prefix.ends_with('.'))
    };
    domain_matches && path_matches(request_path, c["path"].as_str().unwrap_or("/"))
}
fn shared_api_auth_cookie_match(
    c: &Value,
    name: &str,
    request_host: &str,
    request_path: &str,
) -> bool {
    if !is_rotated_api_auth_cookie(name) || !trusted_cookie_target_host(request_host) {
        return false;
    }
    let domain = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
    // Allow legacy drive-pc/domainless AND widened `.quark.cn` rotated auth cookies to
    // reach trusted sibling media/CDN hosts (including `*.uc.cn`).
    let is_shared_auth = domain.is_empty()
        || (domain == "drive-pc.quark.cn" && c["hostOnly"] == true)
        || (domain == "quark.cn" && c["hostOnly"] != true);
    is_shared_auth && path_matches(request_path, c["path"].as_str().unwrap_or("/"))
}
fn cookie_header_matching(doc: &Value, request_host: &str, request_path: &str) -> String {
    let now = now_ms();
    let mut cookies = doc["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["expires"].as_i64().is_none_or(|v| v > now))
        .filter(|c| {
            let Some(name) = c["name"].as_str() else {
                return false;
            };
            let Some(value) = c["value"].as_str() else {
                return false;
            };
            cookie_valid(name, value)
                && cookie_domain_and_path_match(c, request_host, request_path)
        })
        .collect::<Vec<_>>();
    // RFC 6265 ordering: a specific-path value precedes a same-name root value.
    cookies.sort_by_key(|c| std::cmp::Reverse(c["path"].as_str().unwrap_or("/").len()));
    cookies
        .iter()
        // The upstream filter already guarantees both fields are strings; going through
        // `filter_map` means a future change to that filter degrades to "cookie omitted"
        // rather than a panic on the request path.
        .filter_map(|c| Some(format!("{}={}", c["name"].as_str()?, c["value"].as_str()?)))
        .collect::<Vec<_>>()
        .join("; ")
}
fn cookie_header_matching_for_url(doc: &Value, request_host: &str, request_path: &str) -> String {
    let now = now_ms();
    let mut cookies = doc["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["expires"].as_i64().is_none_or(|v| v > now))
        .filter(|c| {
            let Some(name) = c["name"].as_str() else {
                return false;
            };
            let Some(value) = c["value"].as_str() else {
                return false;
            };
            cookie_valid(name, value)
                && (cookie_domain_and_path_match(c, request_host, request_path)
                    || shared_api_auth_cookie_match(c, name, request_host, request_path))
        })
        .collect::<Vec<_>>();
    cookies.sort_by_key(|c| {
        (
            std::cmp::Reverse(c["path"].as_str().unwrap_or("/").len()),
            std::cmp::Reverse(c["domain"].as_str().unwrap_or("").trim_start_matches('.').len()),
        )
    });
    cookies
        .iter()
        .filter_map(|c| Some(format!("{}={}", c["name"].as_str()?, c["value"].as_str()?)))
        .collect::<Vec<_>>()
        .join("; ")
}
pub(crate) fn earliest_critical_cookie_expiry_ms(doc: &Value) -> Option<i64> {
    use std::collections::HashMap;
    // Track the best (latest) expiry per critical API cookie name matching
    // drive-pc.quark.cn/1/clouddrive/. `None` denotes an active session cookie
    // with no expiry, which outlives any expired sibling of the same name.
    let mut best_by_name: HashMap<&str, Option<i64>> = HashMap::new();
    for c in doc["cookies"].as_array().into_iter().flatten() {
        let Some(name) = c["name"].as_str() else {
            continue;
        };
        if !matches!(name, "__pus" | "__kp" | "__kps" | "__uid" | "__puus") {
            continue;
        }
        let Some(value) = c["value"].as_str() else {
            continue;
        };
        if !cookie_valid(name, value)
            || !cookie_domain_and_path_match(c, "drive-pc.quark.cn", "/1/clouddrive/")
        {
            continue;
        }
        let exp = c["expires"].as_i64();
        best_by_name
            .entry(name)
            .and_modify(|cur| match (*cur, exp) {
                (None, _) | (_, None) => *cur = None,
                (Some(a), Some(b)) => *cur = Some(a.max(b)),
            })
            .or_insert(exp);
    }
    best_by_name.into_values().flatten().min()
}

/// Retire the separate authorization material left by older builds.
/// Never copy a ticket, device ID or an old rejection into the active session.
pub(crate) fn retire_legacy_auth(doc: &mut Value) -> bool {
    doc.as_object_mut().is_some_and(|obj| obj.remove("auxAuth").is_some())
}

pub(crate) fn fast_selected(doc: &Value) -> bool {
    doc["settings"]["downloadChannel"] == "fast"
        && doc["expired"] != true
        && doc["accountBinding"].as_str().is_some_and(|v| !v.is_empty())
        && doc["fastDownloadBinding"] == doc["accountBinding"]
}

pub(crate) fn account_state(doc: &Value) -> Value {
    let account = &doc["account"];
    let logged_in = !cookie_header(doc).is_empty() && doc["expired"] != true;
    json!({
        "loggedIn": logged_in,
        "expired": doc["expired"] == true && doc["cookies"].as_array().is_some_and(|a| !a.is_empty()),
        "nickname": account["nickname"].as_str().unwrap_or(""),
        "avatar": inline_avatar(&account["avatar"]).unwrap_or(""),
        "memberLabel": member_label(account),
        "memberTier": normalized_member_tier_token(account["memberTier"].as_str().unwrap_or("")),
        "userId": account["userId"].as_str().unwrap_or(""),
        "fastCredReady": logged_in,
        "fastReauthRequired": false
    })
}
pub(crate) fn member_label(account: &Value) -> &str {
    match normalized_member_tier_token(account["memberTier"].as_str().unwrap_or("")) {
        "Z_VIP" => "Z VIP",
        "SUPER_VIP" => "超级会员",
        "88VIP" => "88VIP 会员",
        "EXP_SVIP" => "体验超级会员",
        "EXP_VIP" => "体验会员",
        "VIP" => "VIP 会员",
        "MINI_VIP" => "轻享会员",
        "NORMAL" => "普通用户",
        _ => account["memberLabel"].as_str().unwrap_or(""),
    }
}
pub(crate) fn normalized_member_tier_token(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "Z_VIP" | "ZVIP" => "Z_VIP",
        "SUPER_VIP" | "SVIP" => "SUPER_VIP",
        "88VIP" | "88_VIP" => "88VIP",
        "EXP_SVIP" => "EXP_SVIP",
        "EXP_VIP" => "EXP_VIP",
        "VIP" => "VIP",
        "MINI_VIP" => "MINI_VIP",
        "NORMAL" => "NORMAL",
        _ => "UNKNOWN",
    }
}
pub(crate) fn classify_member_tier(env: &Value) -> Option<&'static str> {
    let candidates = [
        &env["data"],
        &env["data"]["member_info"],
        &env["data"]["member"],
        env,
    ];
    let mut base_tier: Option<&'static str> = None;
    let mut has_88vip_marker = false;
    let mut has_vip88_identity = false;
    for container in candidates {
        has_vip88_identity |= container["vip88_new"] == true;
        if let Some(identities) = container["identity"].as_array() {
            for item in identities {
                let id_type = item["user_identity_type"].as_i64();
                if id_type == Some(4)
                    || (id_type != Some(5) && item["extra"]["vip88_new"] == true)
                {
                    has_vip88_identity = true;
                }
            }
        }
        if let Some(mt) = container["member_type"].as_str() {
            let up = mt.trim().to_ascii_uppercase();
            if up.contains("88") && up.contains("VIP") {
                has_88vip_marker = true;
            }
            let tok = normalized_member_tier_token(&up);
            if tok != "UNKNOWN" && base_tier.is_none() {
                base_tier = Some(tok);
            }
        }
        if let Some(obj) = container["subscribe_pay_channel_map"].as_object() {
            for (k, v) in obj {
                let ku = k.to_ascii_uppercase();
                let vu = v.as_str().unwrap_or("").to_ascii_uppercase();
                if (ku.contains("88") && ku.contains("VIP"))
                    || (vu.contains("88") && vu.contains("VIP"))
                {
                    has_88vip_marker = true;
                }
            }
        }
        if let Some(ch) = container["subscribe_pay_channel"].as_str() {
            let cu = ch.to_ascii_uppercase();
            if cu.contains("88") && cu.contains("VIP") {
                has_88vip_marker = true;
            }
        }
        if let Some(obj) = container["member_status"].as_object() {
            for (k, v) in obj {
                if k.to_ascii_uppercase().contains("88")
                    && (v.as_i64() == Some(4)
                        || v.as_str()
                            .is_some_and(|s| matches!(s.to_ascii_uppercase().as_str(), "VALID" | "EFFECTIVE" | "ACTIVE")))
                {
                    has_88vip_marker = true;
                }
            }
        }
        for label_key in ["member_label", "member_type_name", "vip_label", "vip_name"] {
            if let Some(s) = container[label_key].as_str() {
                let su = s.to_ascii_uppercase();
                if su.contains("88VIP") {
                    has_88vip_marker = true;
                }
            }
        }
    }
    match base_tier {
        Some("Z_VIP") => Some("Z_VIP"),
        Some("SUPER_VIP") => Some("SUPER_VIP"),
        _ if has_vip88_identity => Some("88VIP"),
        Some(other) => {
            if has_88vip_marker
                && matches!(other, "VIP" | "MINI_VIP" | "EXP_SVIP" | "EXP_VIP" | "NORMAL")
            {
                Some("88VIP")
            } else {
                Some(other)
            }
        }
        None if has_88vip_marker => Some("88VIP"),
        None => None,
    }
}
pub(crate) fn normalize_external(value: Value) -> Result<Value> {
    let list = value
        .as_array()
        .ok_or_else(|| Error::new("INVALID_ARG", "Cookie 必须为数组"))?;
    if list.len() > 1024 {
        return Err(Error::new("INVALID_ARG", "Cookie 数量过多"));
    }
    let mut out = Vec::<Value>::new();
    let mut total_bytes = 0usize;
    for c in list {
        let name = c["name"].as_str().unwrap_or("").trim();
        let value = c["value"].as_str().unwrap_or("");
        let domain = c["domain"]
            .as_str()
            .unwrap_or("")
            .trim_start_matches('.')
            .to_ascii_lowercase();
        if !cookie_valid(name, value) || !trusted_domain(&domain) {
            continue;
        }
        let expires = millis(
            c.get("expires")
                .or_else(|| c.get("expirationDate"))
                .unwrap_or(&Value::Null),
        );
        if expires.is_some_and(|v| v <= now_ms()) {
            continue;
        }
        total_bytes = total_bytes.saturating_add(name.len() + value.len() + 2);
        if total_bytes > 64 * 1024 {
            return Err(Error::new("INVALID_ARG", "Cookie 资料过大"));
        }
        let record = json!({"name":name,"value":value,"domain":domain,"path":c["path"].as_str().filter(|p|p.starts_with('/')).unwrap_or("/"),"expires":expires,"hostOnly":c["hostOnly"]==true,"httpOnly":c["httpOnly"]==true,"secure":c["secure"]==true,"sameSite":c["sameSite"]});
        if let Some(index) = out.iter().position(|p| cookie_identity(p, &record)) {
            out[index] = record;
        } else {
            out.push(record);
        }
    }
    Ok(Value::Array(out))
}
pub(crate) fn merge_set_cookie(doc: &mut Value, headers: &[String], response_path: &str) -> bool {
    merge_set_cookie_for_host(doc, headers, "drive-pc.quark.cn", response_path, false)
}

fn is_quark_auth_cookie(name: &str) -> bool {
    matches!(
        name,
        "__pus"
            | "__puus"
            | "__uus"
            | "__kuus"
            | "__kp"
            | "__kps"
            | "__uid"
            | "__pu"
            | "__pc"
            | "b-user-id"
    ) || name.starts_with("__")
}

/// A browser import may contain unrelated sessions for the two hosts.
/// Use only unambiguous credentials applicable to both exact request URLs.
pub(crate) fn shared_login_header(doc: &Value, profile_url: &reqwest::Url) -> Option<String> {
    let drive = cookie_header_for_path(doc, "/1/clouddrive/config");
    let profile = cookie_header_for_url(doc, profile_url);
    fn auth_pairs(header: &str) -> Vec<(&str, &str)> {
        let mut pairs: Vec<_> = header.split("; ")
            .filter_map(|pair| pair.split_once('='))
            .filter(|(name, _)| is_quark_auth_cookie(name))
            .collect();
        pairs.sort_unstable();
        pairs
    }
    let pairs = auth_pairs(&drive);
    if !pairs.iter().any(|(name, value)| matches!(*name, "__pus" | "__puus" | "__kps") && !value.is_empty())
        || pairs.windows(2).any(|p| p[0].0 == p[1].0)
        || pairs != auth_pairs(&profile)
    {
        return None;
    }
    Some(profile)
}

pub(crate) fn summarize_set_cookie_names(headers: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for raw in headers {
        let Ok(parsed) = Cookie::parse(raw.as_str()) else {
            continue;
        };
        let dom = parsed
            .domain()
            .map(|d| d.trim().to_owned())
            .filter(|d| !d.is_empty())
            .unwrap_or_else(|| "host".to_owned());
        let path = parsed.path().unwrap_or("-");
        let empty_tag = if parsed.value().is_empty() { ",empty" } else { "" };
        out.push(format!("{}(dom={dom},path={path}{empty_tag})", parsed.name()));
    }
    out
}

pub(crate) fn cookie_names_for_path(doc: &Value, request_path: &str) -> Vec<String> {
    let now = now_ms();
    doc["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["expires"].as_i64().is_none_or(|v| v > now))
        .filter(|c| {
            let Some(name) = c["name"].as_str() else {
                return false;
            };
            let Some(value) = c["value"].as_str() else {
                return false;
            };
            let domain = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
            let domain_matches = if domain.is_empty() {
                true
            } else if c["hostOnly"] == true {
                "drive-pc.quark.cn" == domain
            } else {
                "drive-pc.quark.cn" == domain
                    || "drive-pc.quark.cn"
                        .strip_suffix(domain)
                        .is_some_and(|prefix| prefix.ends_with('.'))
            };
            cookie_valid(name, value)
                && domain_matches
                && path_matches(request_path, c["path"].as_str().unwrap_or("/"))
        })
        .filter_map(|c| {
            let name = c["name"].as_str()?;
            let dom = c["domain"].as_str().unwrap_or("host");
            let path = c["path"].as_str().unwrap_or("/");
            Some(format!("{name}(dom={dom},path={path})"))
        })
        .collect()
}

pub(crate) fn merge_set_cookie_for_host(
    doc: &mut Value,
    headers: &[String],
    origin_host: &str,
    response_path: &str,
    widen_domainless_auth: bool,
) -> bool {
    let origin = origin_host.trim().trim_start_matches('.').to_ascii_lowercase();
    let original = doc["cookies"].clone();
    let mut cookies = doc["cookies"].as_array().cloned().unwrap_or_default();
    let now = now_ms();
    for raw in headers {
        let Ok(parsed) = Cookie::parse(raw.as_str()) else {
            continue;
        };
        if !cookie_valid(parsed.name(), parsed.value()) {
            continue;
        }
        let explicit_domain = parsed
            .domain()
            .map(|d| d.trim_start_matches('.').to_ascii_lowercase())
            .filter(|d| !d.is_empty());
        let expires = if let Some(age) = parsed.max_age() {
            Some(now.saturating_add(age.whole_seconds().saturating_mul(1000)))
        } else {
            parsed
                .expires_datetime()
                .map(|d| (d.unix_timestamp_nanos() / 1_000_000) as i64)
        };
        let is_deletion = expires.is_some_and(|v| v <= now) || parsed.value().is_empty();
        let is_api_auth = is_quark_api_host(&origin) && is_rotated_api_auth_cookie(parsed.name());
        let should_widen_auth = widen_domainless_auth
            && !is_deletion
            && is_quark_auth_cookie(parsed.name())
            && trusted_domain(&origin);
        let should_widen_api_auth = explicit_domain.is_none() && !is_deletion && is_api_auth;
        let (domain, host_only) = match explicit_domain.as_deref() {
            Some(dom) => {
                if !trusted_domain(dom) {
                    continue;
                }
                let origin_matches_domain = origin == dom
                    || origin
                        .strip_suffix(dom)
                        .is_some_and(|prefix| prefix.ends_with('.'));
                if !origin_matches_domain {
                    continue;
                }
                if should_widen_auth && dom == origin {
                    // Quark's /account/info?lw=scan can scope auth cookies to Domain=pan.quark.cn;
                    // widen live Quark auth cookies across *.quark.cn so drive-pc.quark.cn receives them.
                    ("quark.cn".to_owned(), false)
                } else {
                    (dom.to_owned(), false)
                }
            }
            None if should_widen_auth || should_widen_api_auth => {
                // Quark's /account/info?lw=scan and API rotation responses sometimes set auth cookies
                // without Domain=; widen them across *.quark.cn so CDN, PDS, and fast-transfer hosts
                // immediately receive the rotated token.
                ("quark.cn".to_owned(), false)
            }
            None => {
                if !trusted_domain(&origin) {
                    continue;
                }
                (origin.clone(), true)
            }
        };
        let default_path = || {
            response_path
                .rsplit_once('/')
                .map(|(prefix, _)| if prefix.is_empty() { "/" } else { prefix })
                .unwrap_or("/")
        };
        let parsed_path = parsed.path().filter(|p| p.starts_with('/'));
        let path = match parsed_path {
            Some(p) if should_widen_auth && p.starts_with("/account") => "/",
            Some(p) => p,
            None if should_widen_auth || should_widen_api_auth => "/",
            None => default_path(),
        };
        if is_deletion && explicit_domain.is_none() && is_api_auth {
            // A domainless deletion (expired or empty value) for a rotated API auth cookie
            // must clear legacy host-only, missing-domain, and widened `.quark.cn` copies
            // without inserting an empty shadow cookie.
            cookies.retain(|c| {
                if c["name"] != parsed.name() {
                    return true;
                }
                let c_path = c["path"].as_str().unwrap_or("/");
                let path_hit = c_path == path || (parsed_path.is_none() && c_path == "/");
                if !path_hit {
                    return true;
                }
                let dom = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
                !((dom == origin && c["hostOnly"] == true)
                    || dom.is_empty()
                    || (dom == "quark.cn" && c["hostOnly"] != true))
            });
            continue;
        }
        let record = json!({"name":parsed.name(),"value":parsed.value(),"domain":domain,"path":path,"expires":expires,"hostOnly":host_only,"httpOnly":parsed.http_only().unwrap_or(false),"secure":parsed.secure().unwrap_or(false),"sameSite":parsed.same_site().map(|s|s.to_string())});
        if is_api_auth && !is_deletion && domain == "quark.cn" && !host_only {
            // Retire any legacy host-only or missing-domain copies for the same name/path
            // whether rotated via widening or explicit `Domain=.quark.cn`, so `.quark.cn`
            // stays the single authoritative value (prevents shadowing and keeps
            // `shared_login_header` unambiguous).
            cookies.retain(|c| {
                if c["name"] != parsed.name() || c["path"].as_str().unwrap_or("/") != path {
                    return true;
                }
                let dom = c["domain"].as_str().unwrap_or("").trim_start_matches('.');
                !((dom == origin && c["hostOnly"] == true) || dom.is_empty())
            });
        }
        let old = cookies.iter().position(|c| cookie_identity(c, &record));
        if expires.is_some_and(|v| v <= now) || (is_api_auth && parsed.value().is_empty()) {
            if let Some(index) = old {
                cookies.remove(index);
            }
            continue;
        }
        if let Some(index) = old {
            let prev = &cookies[index];
            let unchanged_except_sliding_expiry = prev["value"] == record["value"]
                && prev["hostOnly"] == record["hostOnly"]
                && prev["httpOnly"] == record["httpOnly"]
                && prev["secure"] == record["secure"]
                && prev["sameSite"] == record["sameSite"]
                && match (prev["expires"].as_i64(), record["expires"].as_i64()) {
                    (Some(a), Some(b)) => b.abs_diff(a) < 300_000,
                    (None, None) => true,
                    _ => false,
                };
            if !unchanged_except_sliding_expiry {
                cookies[index] = record;
            }
        } else {
            cookies.push(record);
        }
    }
    let next = Value::Array(cookies);
    if next == original {
        return false;
    }
    doc["cookies"] = next;
    true
}
pub(crate) fn default_update_channel_for_version(version: &str) -> &'static str {
    let lower = version.trim().to_ascii_lowercase();
    if lower.contains("-beta") || lower.contains("-alpha") || lower.contains("-rc") {
        "beta"
    } else {
        "stable"
    }
}

pub(crate) fn default_update_channel() -> &'static str {
    default_update_channel_for_version(env!("CARGO_PKG_VERSION"))
}

fn is_temp_like_dir(path: &Path) -> bool {
    let tmp = std::env::temp_dir();
    if path == tmp || path == Path::new("/tmp") || path == Path::new("/var/tmp") {
        return true;
    }
    if let (Ok(a), Ok(b)) = (std::fs::canonicalize(path), std::fs::canonicalize(&tmp)) {
        if a == b {
            return true;
        }
    }
    false
}

pub(crate) fn default_download_dir_with(
    xdg_download: Option<PathBuf>,
    home_dir: Option<PathBuf>,
    profile_dir: Option<&Path>,
) -> PathBuf {
    if let Some(dir) = xdg_download.filter(|d| !d.as_os_str().is_empty() && d.is_absolute() && !is_temp_like_dir(d)) {
        return dir;
    }
    if let Some(home) = home_dir.filter(|h| !h.as_os_str().is_empty() && h.is_absolute() && !is_temp_like_dir(h) && h.is_dir()) {
        return home.join("Downloads");
    }
    if let Some(profile) = profile_dir.filter(|p| !p.as_os_str().is_empty()) {
        return profile.join("downloads");
    }
    std::env::current_dir()
        .map(|d| d.join("downloads"))
        .unwrap_or_else(|_| std::env::temp_dir().join("quark-drive-lite-downloads"))
}

fn default_download_dir(profile_dir: Option<&Path>) -> PathBuf {
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir);
    default_download_dir_with(dirs::download_dir(), home, profile_dir)
}

fn has_windows_drive_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

pub(crate) fn validate_download_dir_for_host(raw: &str, windows_host: bool) -> Result<String> {
    if raw.trim().is_empty() {
        return Err(Error::new("INVALID_ARG", "下载目录不能为空"));
    }
    if raw.len() > 4096 || raw.contains('\0') || raw.contains('\n') || raw.contains('\r') {
        return Err(Error::new("INVALID_ARG", "下载目录路径包含非法字符或过长"));
    }
    if windows_host {
        let bytes = raw.as_bytes();
        let is_drive_abs = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        let is_unc = raw.starts_with(r"\\") && {
            let rest = &raw[2..];
            let mut parts = rest.split(['\\', '/']).filter(|s| !s.is_empty());
            parts.next().is_some() && parts.next().is_some()
        };
        if !is_drive_abs && !is_unc {
            return Err(Error::new(
                "INVALID_ARG",
                "下载目录必须是完整的 Windows 绝对路径（例如 C:\\Downloads）",
            ));
        }
    } else {
        if has_windows_drive_prefix(raw) {
            return Err(Error::new(
                "INVALID_ARG",
                "当前系统不支持 Windows 盘符路径，请输入以 / 开头的绝对路径",
            ));
        }
        if !raw.starts_with('/') {
            return Err(Error::new(
                "INVALID_ARG",
                "下载目录必须是绝对路径（以 / 开头）",
            ));
        }
        if Path::new(raw)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return Err(Error::new("INVALID_ARG", "下载目录不能包含 .. 上级目录段"));
        }
    }
    Ok(raw.to_owned())
}

pub(crate) fn validate_download_dir(raw: &str) -> Result<String> {
    validate_download_dir_for_host(raw, cfg!(windows))
}

const LEGACY_UI_FEATURE_SWITCH_KEYS: [&str; 6] = [
    "previewSubtitlesEnabled",
    "speedCouponEnabled",
    "storageBreakdownEnabled",
    "folderStatsEnabled",
    "fileHistoryEnabled",
    "recycleBinEnabled",
];

pub(crate) fn settings(doc: &Value) -> Value {
    settings_for_profile(doc, None)
}

pub(crate) fn settings_for_profile(doc: &Value, profile_dir: Option<&Path>) -> Value {
    let mut defaults = json!({
            "downloadDir": default_download_dir(profile_dir).to_string_lossy(),
            "askDownloadDir":false,
            "uploadConcurrency":3,
            "downloadConcurrency":2,
            "downloadChannel":"standard",
            "downloadParallel":16,
            "backgroundMetadataTimeoutSeconds":10,
            "downloadStrategy":"auto",
            "uploadPartConcurrency":4,
            "allowHttpTransfer":false,
            "theme":"light",
            "aiBetaEnabled":false,
            "serverOptIn":false,
            "telemetryOptIn":false,
            "updateChannel": default_update_channel(),
            "announcementTargeting":false,
            "serverPrompted":false,
            "tutorialSeen":false,
            "clipboardShareDetect":true,
            "viewMode":"list",
            "sortBy":"file_type:asc,updated_at:desc"
        });
    crate::features::legacy_defaults(&mut defaults);
    let mut result = merge_settings(defaults, doc["settings"].clone());
    if !fast_selected(doc) {
        result["downloadChannel"] = json!("standard");
    }
    result
}
pub(crate) fn merge_settings(mut base: Value, patch: Value) -> Value {
    let Some(p) = patch.as_object() else {
        return base;
    };
    crate::features::merge(&mut base, p);
    for key in LEGACY_UI_FEATURE_SWITCH_KEYS {
        if let Some(enabled) = p.get(key).and_then(Value::as_bool) {
            base[key] = json!(enabled);
        }
    }
    if let Some(dir) = p
        .get("downloadDir")
        .and_then(Value::as_str)
        .filter(|s| validate_download_dir(s).is_ok())
    {
        base["downloadDir"] = json!(dir);
    }
    if let Some(value) = p
        .get("backgroundMetadataTimeoutSeconds")
        .and_then(|v| {
            v.as_f64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .filter(|v| v.is_finite())
    {
        base["backgroundMetadataTimeoutSeconds"] = json!(value.floor().clamp(0.0, 600.0) as u64);
    }
    if let Some(ask) = p.get("askDownloadDir").and_then(Value::as_bool) {
        base["askDownloadDir"] = json!(ask);
    }
    for (key, max_val) in [
        ("uploadConcurrency", 16.0_f64),
        ("downloadConcurrency", 16.0_f64),
        ("downloadParallel", 64.0_f64),
        ("uploadPartConcurrency", 32.0_f64),
    ] {
        if let Some(value) = p
            .get(key)
            .and_then(|v| {
                v.as_f64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .filter(|v| v.is_finite())
        {
            base[key] = json!(value.floor().clamp(1.0, max_val) as u64);
        }
    }
    if let Some(strategy) = p
        .get("downloadStrategy")
        .and_then(Value::as_str)
        .filter(|s| ["auto", "sequential", "parallel"].contains(s))
    {
        base["downloadStrategy"] = json!(strategy);
    }
    if let Some(ch) = p
        .get("downloadChannel")
        .and_then(Value::as_str)
        .filter(|s| ["fast", "standard"].contains(s))
    {
        base["downloadChannel"] = json!(ch);
    }
    if let Some(theme) = p.get("theme") {
        base["theme"] = json!(match theme.as_str() {
            Some("dark") => "dark",
            Some("system") => "system",
            _ => "light",
        });
    }
    if let Some(channel @ ("stable" | "beta")) = p.get("updateChannel").and_then(Value::as_str) {
        base["updateChannel"] = json!(channel);
    }
    if let Some(targeting) = p.get("announcementTargeting").and_then(Value::as_bool) {
        base["announcementTargeting"] = json!(targeting);
    }
    if let Some(allow_http) = p.get("allowHttpTransfer").and_then(Value::as_bool) {
        base["allowHttpTransfer"] = json!(allow_http);
    }
    if let Some(opt_in) = p.get("serverOptIn").and_then(Value::as_bool) {
        base["serverOptIn"] = json!(opt_in);
    }
    if let Some(opt_in) = p.get("telemetryOptIn").and_then(Value::as_bool) {
        base["telemetryOptIn"] = json!(opt_in);
    }
    if let Some(prompted) = p.get("serverPrompted").and_then(Value::as_bool) {
        base["serverPrompted"] = json!(prompted);
    }
    if let Some(tut) = p.get("tutorialSeen").and_then(Value::as_bool) {
        base["tutorialSeen"] = json!(tut);
    }
    if let Some(view_mode) = p
        .get("viewMode")
        .and_then(Value::as_str)
        .filter(|s| ["list", "grid"].contains(s))
    {
        base["viewMode"] = json!(view_mode);
    }
    if let Some(sort_by) = p.get("sortBy").and_then(Value::as_str).filter(|s| {
        [
            "file_type:asc,updated_at:desc",
            "file_type:asc,updated_at:asc",
            "file_type:asc,file_name:asc",
            "file_type:asc,file_name:desc",
            "file_type:asc,size:desc",
            "file_type:asc,size:asc",
        ]
        .contains(s)
    }) {
        base["sortBy"] = json!(sort_by);
    }
    base
}
pub(crate) fn merge_cached_user_info(info: &mut Value, cached: &Value) {
    // Reuse only normalized fields of this same generation, never raw API data.
    for key in ["nickname", "memberLabel", "memberTier", "userId"] {
        if info[key]
            .as_str()
            .is_none_or(|s| s.is_empty() || (key == "memberTier" && s == "UNKNOWN"))
        {
            if let Some(value) = cached[key].as_str().filter(|s| !s.is_empty()) {
                info[key] = json!(if key == "memberTier" {
                    normalized_member_tier_token(value)
                } else {
                    value
                });
            }
        }
    }
}
pub(crate) const MAX_AVATAR_BYTES: usize = 512 * 1024;

pub(crate) fn inline_avatar(value: &Value) -> Option<&str> {
    let value = value.as_str()?;
    if value.len() > MAX_AVATAR_BYTES.div_ceil(3) * 4 + 32 {
        return None;
    }
    let (mime, body) = value.strip_prefix("data:image/")?.split_once(";base64,")?;
    (matches!(mime, "png" | "jpeg" | "gif" | "webp") && !body.is_empty()).then_some(value)
}

pub(crate) fn avatar_url(value: &Value) -> Option<reqwest::Url> {
    let raw = value.as_str()?;
    if raw.len() > 4096 {
        return None;
    }
    let mut url = if raw.starts_with("//") {
        reqwest::Url::parse(&format!("https:{raw}"))
    } else {
        reqwest::Url::parse(raw)
    }
    .ok()?;
    let allow_host = matches!(url.host_str(), Some("image.quark.cn" | "image.uc.cn"));
    if !allow_host
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return None;
    }
    match url.scheme() {
        "https" => Some(url),
        "http" => {
            url.set_scheme("https").ok()?;
            Some(url)
        }
        _ => None,
    }
}

pub(crate) fn encode_avatar(bytes: &[u8]) -> Option<String> {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    if bytes.len() > MAX_AVATAR_BYTES {
        return None;
    }
    let mime = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "webp"
    } else {
        return None;
    };
    Some(format!(
        "data:image/{mime};base64,{}",
        STANDARD.encode(bytes)
    ))
}

pub(crate) fn merge_user_info(out: &mut Value, env: &Value) {
    if out["memberTier"]
        .as_str()
        .is_none_or(|s| s.is_empty() || s == "UNKNOWN")
    {
        if let Some(tier) = classify_member_tier(env) {
            out["memberTier"] = json!(tier);
        }
    }
    let mut candidates = vec![&env["data"], &env["metadata"], env];
    for key in ["user_info", "userInfo", "member_info", "memberInfo"] {
        candidates.push(&env[key]);
        candidates.push(&env["data"][key]);
    }
    for key in ["member", "user", "profile", "account"] {
        candidates.push(&env["data"][key]);
    }
    for value in candidates {
        for (target, keys) in [
            (
                "nickname",
                &[
                    "nickname",
                    "nick_name",
                    "nickName",
                    "user_name",
                    "userName",
                    "display_name",
                    "displayName",
                ][..],
            ),
            (
                "avatar",
                &[
                    "avatarUri",
                    "avatar_uri",
                    "avatar",
                    "avatar_url",
                    "avatarUrl",
                    "head_image",
                    "headImage",
                    "head_img",
                    "headImg",
                    "portrait",
                ][..],
            ),
            (
                "memberLabel",
                &[
                    "member_label",
                    "memberLabel",
                    "member_type_name",
                    "memberTypeName",
                    "vip_label",
                    "vipLabel",
                    "vip_name",
                    "vipName",
                    "member_name",
                    "memberName",
                    "level_name",
                    "levelName",
                ][..],
            ),
            ("userId", &["user_id", "userId", "uid"][..]),
        ] {
            if out[target].as_str().is_some_and(|s| !s.is_empty()) {
                continue;
            }
            if let Some(s) = keys
                .iter()
                .filter_map(|key| {
                    value[*key]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| s.trim().to_owned())
                        .or_else(|| {
                            (target == "userId")
                                .then(|| value[*key].as_u64().map(|n| n.to_string()))
                                .flatten()
                        })
                })
                .next()
            {
                out[target] = json!(s);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn external_seconds_and_api_scope() {
        let out = normalize_external(json!([
            {"name":"a","value":"one","domain":".quark.cn","expires":now_ms()/1000+60},
            {"name":"b","value":"two","domain":"pan.quark.cn","expirationDate":now_ms()/1000+60},
            {"name":"c","value":"evil","domain":"attacker.example"},
            {"name":"d","value":"bad\r\nInjected: value","domain":".quark.cn"}
        ]))
        .unwrap();
        assert_eq!(out.as_array().unwrap().len(), 2);
        assert!(out[0]["expires"].as_i64().unwrap() > now_ms());
        assert_eq!(cookie_header(&json!({"cookies":out})), "a=one");
    }
    #[test]
    fn rotation_and_max_age_precedence() {
        let mut doc =
            json!({"cookies":[{"name":"a","value":"old","domain":"quark.cn","path":"/"}]});
        merge_set_cookie(
            &mut doc,
            &["a=new; Domain=.quark.cn; Path=/; Max-Age=60; Expires=Wed, 01 Jan 2020 00:00:00 GMT".into()],
            "/1/clouddrive/config",
        );
        assert_eq!(cookie_header(&doc), "a=new");
        merge_set_cookie(
            &mut doc,
            &["a=gone; Domain=.quark.cn; Path=/; Max-Age=0".into()],
            "/1/clouddrive/config",
        );
        assert_eq!(cookie_header(&doc), "");
    }
    #[test]
    fn settings_bounds_and_unknown_field_rejection() {
        let s = merge_settings(
            settings(&json!({})),
            json!({"uploadConcurrency":999,"downloadParallel":0,"askDownloadDir":true,"downloadDir":false,"theme":"dark","cookie":"never"}),
        );
        assert_eq!(s["uploadConcurrency"], 16);
        assert_eq!(s["downloadParallel"], 1);
        assert_eq!(s["askDownloadDir"], true);
        assert_eq!(s["theme"], "dark");
        assert!(s.get("cookie").is_none());
        assert!(s["downloadDir"].is_string());
    }

    #[test]
    fn aud15_settings_clamps_enforce_safe_bounds_on_extreme_values() {
        let base = settings(&json!({}));
        let high = merge_settings(
            base.clone(),
            json!({
                "uploadConcurrency": 99999,
                "downloadConcurrency": 99999,
                "downloadParallel": 99999,
                "uploadPartConcurrency": 99999,
                "backgroundMetadataTimeoutSeconds": 999999
            }),
        );
        assert_eq!(high["uploadConcurrency"], 16);
        assert_eq!(high["downloadConcurrency"], 16);
        assert_eq!(high["downloadParallel"], 64);
        assert_eq!(high["uploadPartConcurrency"], 32);
        assert_eq!(high["backgroundMetadataTimeoutSeconds"], 600);

        let low_zero = merge_settings(
            base.clone(),
            json!({
                "uploadConcurrency": 0,
                "downloadConcurrency": 0,
                "downloadParallel": 0,
                "uploadPartConcurrency": 0,
                "backgroundMetadataTimeoutSeconds": 0
            }),
        );
        assert_eq!(low_zero["uploadConcurrency"], 1);
        assert_eq!(low_zero["downloadConcurrency"], 1);
        assert_eq!(low_zero["downloadParallel"], 1);
        assert_eq!(low_zero["uploadPartConcurrency"], 1);
        assert_eq!(low_zero["backgroundMetadataTimeoutSeconds"], 0);

        let negative = merge_settings(
            base,
            json!({
                "uploadConcurrency": -5,
                "downloadConcurrency": -5,
                "downloadParallel": -5,
                "uploadPartConcurrency": -5,
                "backgroundMetadataTimeoutSeconds": -5
            }),
        );
        assert_eq!(negative["uploadConcurrency"], 1);
        assert_eq!(negative["downloadConcurrency"], 1);
        assert_eq!(negative["downloadParallel"], 1);
        assert_eq!(negative["uploadPartConcurrency"], 1);
        assert_eq!(negative["backgroundMetadataTimeoutSeconds"], 0);
    }
    #[test]
    fn scoped_cookie_rotation_does_not_destroy_sibling_or_specific_path_cookie() {
        let cookies = normalize_external(json!([
            {"name":"same","value":"root","domain":"quark.cn","path":"/"},
            {"name":"same","value":"sibling","domain":"pan.quark.cn","path":"/"},
            {"name":"same","value":"specific","domain":"drive-pc.quark.cn","path":"/1/clouddrive/file"},
            {"name":"host","value":"only","domain":"quark.cn","path":"/","hostOnly":true}
        ])).unwrap();
        assert_eq!(cookies.as_array().unwrap().len(), 4);
        let mut doc = json!({"cookies":cookies});
        assert_eq!(
            cookie_header_for_path(&doc, "/1/clouddrive/file/sort"),
            "same=specific; same=root"
        );
        assert_eq!(
            cookie_header_for_path(&doc, "/1/clouddrive/filename"),
            "same=root"
        );
        merge_set_cookie(
            &mut doc,
            &["same=rotated; Domain=.quark.cn; Path=/".into()],
            "/1/clouddrive/config",
        );
        assert_eq!(
            cookie_header_for_path(&doc, "/1/clouddrive/file/sort"),
            "same=specific; same=rotated"
        );
        merge_set_cookie(
            &mut doc,
            &["same=deleted; Domain=.quark.cn; Path=/; Max-Age=0".into()],
            "/1/clouddrive/config",
        );
        assert_eq!(
            cookie_header_for_path(&doc, "/1/clouddrive/file/sort"),
            "same=specific"
        );
        assert!(doc["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["value"] == "sibling"));
    }

    #[test]
    fn settings_strategies_and_stable_identity_have_no_credential_fallback() {
        let defaults = settings(&json!({}));
        assert_eq!(defaults["downloadParallel"], 16);
        assert_eq!(defaults["uploadConcurrency"], 3);
        assert_eq!(defaults["uploadPartConcurrency"], 4);
        assert_eq!(defaults["downloadChannel"], "standard");
        assert_eq!(defaults["downloadStrategy"], "auto");
        assert_eq!(defaults["allowHttpTransfer"], false);
        let patched = merge_settings(defaults, json!({"downloadStrategy":"parallel","allowHttpTransfer":true}));
        assert_eq!(patched["downloadStrategy"], "parallel");
        assert_eq!(patched["allowHttpTransfer"], true);
        assert_eq!(
            merge_settings(patched, json!({"downloadStrategy":"arbitrary"}))["downloadStrategy"],
            "parallel"
        );
        let mut account = json!({"userId":""});
        merge_user_info(
            &mut account,
            &json!({"data":{"id":"plan-id", "member_id":"membership-id"},"metadata":{"id":"request-id"}}),
        );
        assert_eq!(account["userId"], "");
        merge_user_info(
            &mut account,
            &json!({"data":{"user_info":{"uid":"stable-user-id"}}}),
        );
        assert_eq!(account["userId"], "stable-user-id");
    }
    #[test]
    fn download_url_cookie_scope_never_leaks_api_host_only_or_path_credentials() {
        let doc = json!({"cookies":[
            {"name":"api", "value":"only", "domain":"drive-pc.quark.cn", "path":"/", "hostOnly":true},
            {"name":"parent", "value":"shared", "domain":"quark.cn", "path":"/"},
            {"name":"file", "value":"scoped", "domain":"quark.cn", "path":"/1/clouddrive/file"},
            {"name":"pan", "value":"login", "domain":"pan.quark.cn", "path":"/", "hostOnly":true}
        ]});
        let parse = |s| reqwest::Url::parse(s).unwrap();
        assert_eq!(
            cookie_header_for_url(&doc, &parse("https://dl-pc.drive.quark.cn/object")),
            "parent=shared"
        );
        assert_eq!(
            cookie_header_for_url(
                &doc,
                &parse("https://drive-pc.quark.cn/1/clouddrive/file/sort")
            ),
            "file=scoped; api=only; parent=shared"
        );
        for url in [
            "http://drive-pc.quark.cn/1/clouddrive/file",
            "https://quark.cn.attacker.example/",
            "https://attacker.example/",
            "https://name@drive-pc.quark.cn/",
        ] {
            assert_eq!(cookie_header_for_url(&doc, &parse(url)), "");
        }
    }
    #[test]
    fn partial_metadata_refresh_preserves_stable_identity_but_updates_present_values() {
        let mut info = json!({"nickname":"new-name", "avatar":"", "memberLabel":"", "userId":""});
        merge_cached_user_info(
            &mut info,
            &json!({"nickname":"old-name", "userId":"stable-id", "cookie":"never-copy"}),
        );
        assert_eq!(info["nickname"], "new-name");
        assert_eq!(info["userId"], "stable-id");
        assert!(info.get("cookie").is_none());
    }
    #[test]
    fn account_profile_reads_browser_avatar_and_labels_confirmed_membership() {
        let mut account = json!({});
        merge_user_info(
            &mut account,
            &json!({"data":{"member_type":"EXP_SVIP","vip88_new":true,"user_id":42}}),
        );
        merge_user_info(
            &mut account,
            &json!({"success":true,"data":{
                "nickname":" 测试用户 ",
                "avatarUri":"//image.quark.cn/o/uop/g/uop/avatar/fixture"
            }}),
        );
        assert_eq!(account["nickname"], "测试用户");
        assert_eq!(account["userId"], "42");
        assert_eq!(account["memberTier"], "88VIP");
        assert_eq!(
            avatar_url(&account["avatar"]).unwrap().as_str(),
            "https://image.quark.cn/o/uop/g/uop/avatar/fixture"
        );
        let status = account_state(&json!({"account": account}));
        assert_eq!(status["memberLabel"], "88VIP 会员");
        assert_eq!(status["avatar"], "");
        assert_eq!(member_label(&json!({"memberTier":"EXP_SVIP"})), "体验超级会员");
        assert_eq!(member_label(&json!({"memberTier":"NORMAL"})), "普通用户");
        assert_eq!(member_label(&json!({"memberTier":"UNKNOWN"})), "");
    }
    #[test]
    fn profile_avatar_keeps_urls_and_active_content_out_of_the_renderer() {
        assert_eq!(
            avatar_url(&json!("http://image.quark.cn/icon.png")).unwrap().as_str(),
            "https://image.quark.cn/icon.png"
        );
        for url in [
            "https://image.quark.cn.attacker.example/icon.png",
            "http://image.quark.cn:8080/icon.png",
            "http://attacker.example/icon.png",
            "https://name@image.quark.cn/icon.png",
            "https://image.quark.cn:8443/icon.png",
            "https://127.0.0.1/icon.png",
        ] {
            assert!(avatar_url(&json!(url)).is_none(), "expected rejection for {url}");
        }
        assert!(encode_avatar(b"<svg xmlns='http://www.w3.org/2000/svg' />").is_none());
        assert!(inline_avatar(&json!("data:image/svg+xml;base64,PHN2Zz4=")).is_none());
        let oversized = vec![0; MAX_AVATAR_BYTES + 1];
        assert!(encode_avatar(&oversized).is_none());
        let image = encode_avatar(b"\x89PNG\r\n\x1a\n").unwrap();
        let status = account_state(&json!({
            "account":{"avatar":image,"avatarSource":"https://image.quark.cn/icon.png"}
        }));
        assert_eq!(status["avatar"], image);
        assert!(status.get("avatarSource").is_none());
    }
    #[test]
    fn non_positive_expires_never_becomes_eternal_cookie() {
        assert_eq!(millis(&json!(0)), Some(0));
        assert_eq!(millis(&json!(-1)), Some(0));
        assert_eq!(millis(&Value::Null), None);
        let out = normalize_external(json!([
            {"name":"zero","value":"1","domain":"quark.cn","expires":0},
            {"name":"neg","value":"2","domain":"quark.cn","expires":-1},
            {"name":"session","value":"3","domain":"quark.cn","expires":null},
            {"name":"future","value":"4","domain":"quark.cn","expires":now_ms()/1000+60}
        ]))
        .unwrap();
        let names: Vec<_> = out
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["session", "future"]);
        // Stored cookies with expires <= 0 are also rejected when building headers.
        let stored = json!({"cookies":[
            {"name":"stale0","value":"1","domain":"quark.cn","path":"/","expires":0},
            {"name":"staleneg","value":"2","domain":"quark.cn","path":"/","expires":-100},
            {"name":"valid","value":"3","domain":"quark.cn","path":"/","expires":null}
        ]});
        assert_eq!(cookie_header(&stored), "valid=3");
    }
    #[test]
    fn ai_beta_defaults_off_and_view_sort_settings_are_whitelisted() {
        let defaults = settings(&json!({}));
        assert_eq!(defaults["aiBetaEnabled"], false);
        assert_eq!(defaults["serverOptIn"], false);
        assert_eq!(defaults["serverPrompted"], false);
        assert_eq!(defaults["viewMode"], "list");
        assert_eq!(defaults["sortBy"], "file_type:asc,updated_at:desc");
        assert_eq!(defaults["tutorialSeen"], false);
        let patched = merge_settings(
            defaults.clone(),
            json!({
                "aiBetaEnabled": true,
                "serverOptIn": true,
                "serverPrompted": true,
                "tutorialSeen": true,
                "viewMode": "grid",
                "sortBy": "file_type:asc,file_name:asc"
            }),
        );
        assert_eq!(patched["aiBetaEnabled"], true);
        assert_eq!(patched["serverOptIn"], true);
        assert_eq!(patched["serverPrompted"], true);
        assert_eq!(patched["tutorialSeen"], true);
        assert_eq!(patched["viewMode"], "grid");
        assert_eq!(patched["sortBy"], "file_type:asc,file_name:asc");
        let rejected = merge_settings(
            patched.clone(),
            json!({
                "aiBetaEnabled": "yes",
                "serverOptIn": "yes",
                "serverPrompted": 1,
                "tutorialSeen": "yes",
                "viewMode": "evil",
                "sortBy": "invalid:desc"
            }),
        );
        assert_eq!(rejected, patched);
    }
    #[test]
    fn member_tier_classification_is_strictly_allowlisted_and_zero_pii() {
        assert_eq!(
            classify_member_tier(&json!({"data":{"member_type":"EXP_SVIP","member_status":{"SUPER_VIP":"MONTH_SUBSCRIBE_CANCEL"}}})),
            Some("EXP_SVIP")
        );
        assert_eq!(
            classify_member_tier(&json!({"data":{"member_type":"SUPER_VIP"}})),
            Some("SUPER_VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({"data":{"member_type":"VIP","subscribe_pay_channel_map":{"VIP":"88VIP_TAOBAO"}}})),
            Some("88VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({
                "data": {
                    "member_type": "EXP_VIP",
                    "identity": [{"user_identity_type": 4, "extra": {"vip88_new": true}}]
                }
            })),
            Some("88VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({
                "data": {
                    "member_type": "NORMAL",
                    "identity": [{"user_identity_type": 4}]
                }
            })),
            Some("88VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({
                "data": {
                    "member_type": "EXP_VIP",
                    "identity": [{"user_identity_type": 5, "extra": {"vip88_new": true}}]
                }
            })),
            Some("EXP_VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({
                "data": {
                    "member_type": "SUPER_VIP",
                    "identity": [{"user_identity_type": 4}]
                }
            })),
            Some("SUPER_VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({
                "data": {
                    "member_type": "Z_VIP",
                    "identity": [{"user_identity_type": 4}]
                }
            })),
            Some("Z_VIP")
        );
        assert_eq!(
            classify_member_tier(&json!({"data":{"member_type":"NORMAL"}})),
            Some("NORMAL")
        );
        assert_eq!(
            classify_member_tier(&json!({"data":{"member_type":"secret_user_123"}})),
            None
        );
    }
    #[test]
    fn merge_set_cookie_reports_unchanged_without_rewriting() {
        let mut doc = json!({"cookies":[]});
        assert!(merge_set_cookie(
            &mut doc,
            &["a=one; Domain=.quark.cn; Path=/".into()],
            "/1/clouddrive/config",
        ));
        assert!(!merge_set_cookie(
            &mut doc,
            &["a=one; Domain=.quark.cn; Path=/".into()],
            "/1/clouddrive/config",
        ));
        assert!(merge_set_cookie(
            &mut doc,
            &["a=two; Domain=.quark.cn; Path=/".into()],
            "/1/clouddrive/config",
        ));
    }

    #[test]
    fn earliest_critical_cookie_ignores_unrelated_hosts_and_shadowed_expired_siblings() {
        let now = now_ms();
        let future = now + 10 * 24 * 3600 * 1000;
        let past = now - 60_000;
        let doc = json!({
            "cookies": [
                { "name": "__pus", "value": "old", "domain": "pan.quark.cn", "hostOnly": true, "path": "/", "expires": past },
                { "name": "__pus", "value": "stale", "domain": "drive-pc.quark.cn", "hostOnly": true, "path": "/", "expires": past },
                { "name": "__pus", "value": "fresh", "domain": "quark.cn", "path": "/", "expires": future },
                { "name": "__puus", "value": "sess", "domain": "quark.cn", "path": "/" }
            ]
        });
        assert_eq!(earliest_critical_cookie_expiry_ms(&doc), Some(future));
    }

    #[test]
    fn default_download_dir_avoids_temp_dir_and_prefers_home_or_profile() {
        let profile = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let xdg = tempfile::tempdir().unwrap();

        // Headless Linux with no XDG and no HOME -> <profile>/downloads (never /tmp)
        let from_profile = default_download_dir_with(None, None, Some(profile.path()));
        assert_eq!(from_profile, profile.path().join("downloads"));
        assert_ne!(from_profile, std::env::temp_dir());

        // HOME=/tmp must not produce /tmp/Downloads; fall back to <profile>/downloads
        let from_tmp_home =
            default_download_dir_with(None, Some(std::env::temp_dir()), Some(profile.path()));
        assert_eq!(from_tmp_home, profile.path().join("downloads"));

        // Non-empty existing HOME -> $HOME/Downloads
        let from_home = default_download_dir_with(None, Some(home.path().to_path_buf()), Some(profile.path()));
        assert_eq!(from_home, home.path().join("Downloads"));

        // Explicit XDG downloads dir wins over HOME and profile
        let from_xdg = default_download_dir_with(
            Some(xdg.path().to_path_buf()),
            Some(home.path().to_path_buf()),
            Some(profile.path()),
        );
        assert_eq!(from_xdg, xdg.path());
    }

    #[test]
    fn download_dir_validation_enforces_host_os_absolute_path_rules() {
        // Unix host rules
        assert!(validate_download_dir_for_host("/var/lib/quark/下载 目录", false).is_ok());
        assert!(validate_download_dir_for_host("/tmp/custom", false).is_ok());
        for bad in [
            "",
            "   ",
            "relative/downloads",
            "./downloads",
            "../downloads",
            r"C:\Downloads",
            "D:/Downloads",
            "c:Downloads",
            r"\\server\share",
            "/tmp/bad\0dir",
            "/tmp/a/../b",
        ] {
            let err = validate_download_dir_for_host(bad, false).unwrap_err();
            assert_eq!(err.code, "INVALID_ARG", "unix should reject {bad:?}");
        }

        // Windows host rules
        for good in [r"C:\Downloads", "D:/下载 目录", r"\\fileserver\share\dir"] {
            assert!(
                validate_download_dir_for_host(good, true).is_ok(),
                "windows should accept {good:?}"
            );
        }
        for bad in ["", "Downloads", "C:Downloads", "/Downloads", r"\Downloads", "C:\\bad\0dir"] {
            let err = validate_download_dir_for_host(bad, true).unwrap_err();
            assert_eq!(err.code, "INVALID_ARG", "windows should reject {bad:?}");
        }
    }

    #[test]
    fn update_channel_defaults_beta_for_prerelease_and_respects_explicit_choice() {
        assert_eq!(default_update_channel_for_version("1.6.0-beta.1"), "beta");
        assert_eq!(default_update_channel_for_version("1.6.0-rc.2"), "beta");
        assert_eq!(default_update_channel_for_version("1.6.0-alpha.1"), "beta");
        assert_eq!(default_update_channel_for_version("1.6.0"), "stable");
        assert_eq!(default_update_channel_for_version("1.5.1"), "stable");

        let defaults = settings(&json!({}));
        assert_eq!(defaults["updateChannel"], default_update_channel());
        let explicit_stable = merge_settings(defaults.clone(), json!({"updateChannel": "stable"}));
        assert_eq!(explicit_stable["updateChannel"], "stable");
        let explicit_beta = merge_settings(explicit_stable.clone(), json!({"updateChannel": "beta"}));
        assert_eq!(explicit_beta["updateChannel"], "beta");
        let ignored = merge_settings(explicit_beta.clone(), json!({"updateChannel": "nightly"}));
        assert_eq!(ignored["updateChannel"], "beta");
    }

    #[test]
    fn theme_allows_system_and_legacy_feature_switches_roundtrip() {
        let defaults = settings(&json!({}));
        assert_eq!(defaults["theme"], "light");
        assert_eq!(
            merge_settings(defaults.clone(), json!({"theme": "system"}))["theme"],
            "system"
        );
        assert_eq!(
            merge_settings(defaults.clone(), json!({"theme": "dark"}))["theme"],
            "dark"
        );
        assert_eq!(
            merge_settings(defaults.clone(), json!({"theme": "neon"}))["theme"],
            "light"
        );

        let switches = json!({
            "previewSubtitlesEnabled": true,
            "speedCouponEnabled": true,
            "storageBreakdownEnabled": true,
            "folderStatsEnabled": true,
            "fileHistoryEnabled": true,
            "recycleBinEnabled": true,
            "unknownSwitch": true
        });
        let merged = merge_settings(defaults, switches);
        for key in LEGACY_UI_FEATURE_SWITCH_KEYS {
            assert_eq!(merged[key], true, "{key} should persist");
        }
        assert!(merged.get("unknownSwitch").is_none());
        let toggled_off = merge_settings(merged, json!({"recycleBinEnabled": false, "fileHistoryEnabled": "bad"}));
        assert_eq!(toggled_off["recycleBinEnabled"], false);
        assert_eq!(toggled_off["fileHistoryEnabled"], true);
    }

    #[test]
    fn rotated_domainless_auth_cookies_reach_cdn_and_fast_transfer_but_never_external() {
        let mut doc = json!({
            "cookies": [
                {"name": "__puus", "value": "legacy-host", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true}
            ]
        });
        assert!(merge_set_cookie_for_host(
            &mut doc,
            &[
                "__puus=rotated-puus; Path=/; HttpOnly".into(),
                "__ktd=rotated-ktd; HttpOnly".into(),
                "ctoken=rotated-ctok; Path=/".into(),
                "_UP_A4A_11_=up-a4a; Path=/".into(),
                "_UP_D_=up-d; Path=/".into(),
                "_UP_F7E_8D_=up-f7e; Path=/".into(),
            ],
            "drive-pc.quark.cn",
            "/1/clouddrive/auth/pc/flush",
            false,
        ));
        // Legacy host-only __puus on drive-pc.quark.cn must be retired so no duplicate exists
        let puus_records: Vec<_> = doc["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["name"] == "__puus")
            .collect();
        assert_eq!(puus_records.len(), 1);
        assert_eq!(puus_records[0]["domain"], "quark.cn");
        assert_eq!(puus_records[0]["hostOnly"], false);
        assert_eq!(puus_records[0]["value"], "rotated-puus");

        let parse = |s| reqwest::Url::parse(s).unwrap();
        for target in [
            "https://dl-pc-zb.drive.quark.cn/file/download/123",
            "https://drive-social-api.quark.cn/1/clouddrive/fast",
            "https://p1.pds.quark.cn/upload/part",
        ] {
            let hdr = cookie_header_for_url(&doc, &parse(target));
            assert!(hdr.contains("__puus=rotated-puus"), "target={target} hdr={hdr}");
            assert!(hdr.contains("__ktd=rotated-ktd"), "target={target} hdr={hdr}");
            assert!(hdr.contains("ctoken=rotated-ctok"), "target={target} hdr={hdr}");
            assert!(hdr.contains("_UP_A4A_11_=up-a4a"), "target={target} hdr={hdr}");
            assert!(hdr.contains("_UP_D_=up-d"), "target={target} hdr={hdr}");
            assert!(hdr.contains("_UP_F7E_8D_=up-f7e"), "target={target} hdr={hdr}");
        }
        for blocked in [
            "https://evil.com/steal",
            "https://quark.cn.evil.com/steal",
            "https://uc.cn.evil.com/steal",
            "http://dl-pc-zb.drive.quark.cn/file",
        ] {
            assert_eq!(
                cookie_header_for_url(&doc, &parse(blocked)),
                "",
                "must not leak to {blocked}"
            );
        }
    }

    #[test]
    fn legacy_host_only_drive_pc_auth_cookie_reaches_quark_and_uc_cdn_only() {
        let doc = json!({
            "cookies": [
                {"name": "__puus", "value": "old-session-puus", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "non_auth", "value": "stay-home", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true}
            ]
        });
        let parse = |s| reqwest::Url::parse(s).unwrap();
        for ok_url in [
            "https://dl-pc-zb.drive.quark.cn/object",
            "https://drive-social-api.quark.cn/api",
            "https://video-cdn.uc.cn/stream.mp4",
        ] {
            let hdr = cookie_header_for_url(&doc, &parse(ok_url));
            assert_eq!(hdr, "__puus=old-session-puus", "url={ok_url}");
        }
        assert_eq!(
            cookie_header_for_url(&doc, &parse("https://evil.com/object")),
            ""
        );
    }

    #[test]
    fn aud02_rotated_cookie_reaches_uc_cn_explicit_domain_retires_legacy_and_deletion_clears_widened() {
        let parse = |s| reqwest::Url::parse(s).unwrap();

        // 1. After domainless API rotation widens __puus/__pus to `quark.cn`, `*.uc.cn` hosts still receive them.
        let mut doc = json!({
            "cookies": [
                {"name": "__puus", "value": "legacy-host", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "__pus", "value": "legacy-empty", "domain": "", "path": "/"}
            ]
        });
        assert!(merge_set_cookie_for_host(
            &mut doc,
            &[
                "__puus=rot-puus; Path=/; HttpOnly".into(),
                "__pus=rot-pus; Path=/; HttpOnly".into(),
            ],
            "drive-pc.quark.cn",
            "/1/clouddrive/auth/pc/flush",
            false,
        ));
        let uc_hdr = cookie_header_for_url(&doc, &parse("https://video-cdn.uc.cn/stream/seg.mp4"));
        assert!(uc_hdr.contains("__puus=rot-puus"), "uc_hdr={uc_hdr}");
        assert!(uc_hdr.contains("__pus=rot-pus"), "uc_hdr={uc_hdr}");
        assert_eq!(
            cookie_header_for_url(&doc, &parse("https://evil.example/stream.mp4")),
            ""
        );

        // 2. Explicit `Domain=.quark.cn` rotation must ALSO retire legacy `drive-pc.quark.cn` (hostOnly)
        // and `domain == ""` copies so no shadow remains and `shared_login_header` stays valid.
        let mut doc_explicit = json!({
            "cookies": [
                {"name": "__puus", "value": "old-host", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "__puus", "value": "old-empty", "domain": "", "path": "/"}
            ]
        });
        assert!(merge_set_cookie_for_host(
            &mut doc_explicit,
            &["__puus=fresh-explicit; Domain=.quark.cn; Path=/; HttpOnly".into()],
            "drive-pc.quark.cn",
            "/1/clouddrive/config",
            false,
        ));
        let puus_list: Vec<_> = doc_explicit["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|c| c["name"] == "__puus")
            .collect();
        assert_eq!(puus_list.len(), 1);
        assert_eq!(puus_list[0]["domain"], "quark.cn");
        assert_eq!(puus_list[0]["value"], "fresh-explicit");
        assert_eq!(
            cookie_header_for_path(&doc_explicit, "/1/clouddrive/config"),
            "__puus=fresh-explicit"
        );
        let profile_url = parse("https://pan.quark.cn/desktop/account/userinfo");
        assert_eq!(
            shared_login_header(&doc_explicit, &profile_url).as_deref(),
            Some("__puus=fresh-explicit")
        );

        // 3. Domainless deletion (`Max-Age=0` OR empty value without Max-Age) removes widened `quark.cn`,
        // legacy `drive-pc.quark.cn` hostOnly, and `""` copies without inserting an empty shadow cookie.
        let mut doc_del = json!({
            "cookies": [
                {"name": "__puus", "value": "widened-live", "domain": "quark.cn", "path": "/", "hostOnly": false},
                {"name": "__puus", "value": "host-live", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "__puus", "value": "empty-dom-live", "domain": "", "path": "/"},
                {"name": "__pus", "value": "widened-pus", "domain": "quark.cn", "path": "/", "hostOnly": false},
                {"name": "keep_me", "value": "alive", "domain": "quark.cn", "path": "/", "hostOnly": false}
            ]
        });
        assert!(merge_set_cookie_for_host(
            &mut doc_del,
            &[
                "__puus=; Path=/; Max-Age=0".into(),
                "__pus=; Path=/".into(),
            ],
            "drive-pc.quark.cn",
            "/1/clouddrive/auth/pc/flush",
            false,
        ));
        let remaining_names: Vec<_> = doc_del["cookies"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["name"].as_str().unwrap())
            .collect();
        assert_eq!(remaining_names, vec!["keep_me"]);
        assert_eq!(cookie_header(&doc_del), "keep_me=alive");
    }

    #[test]
    fn aud27_cookie_header_for_host_and_path_scopes_drive_web_vs_drive_pc() {
        let doc = json!({
            "cookies": [
                {"name": "__pus", "value": "shared", "domain": "quark.cn", "path": "/", "hostOnly": false},
                {"name": "__puus", "value": "legacy-pc-auth", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "pc_only", "value": "pc-val", "domain": "drive-pc.quark.cn", "path": "/", "hostOnly": true},
                {"name": "web_only", "value": "web-val", "domain": "drive.quark.cn", "path": "/", "hostOnly": true}
            ]
        });
        let web_hdr = cookie_header_for_host_and_path(&doc, "drive.quark.cn", "/1/clouddrive/file/v2/play");
        assert!(web_hdr.contains("__pus=shared"), "web_hdr={web_hdr}");
        assert!(web_hdr.contains("__puus=legacy-pc-auth"), "web_hdr={web_hdr}");
        assert!(web_hdr.contains("web_only=web-val"), "web_hdr={web_hdr}");
        assert!(!web_hdr.contains("pc_only="), "drive-pc non-auth leaked to drive.quark.cn: {web_hdr}");

        let pc_hdr = cookie_header_for_host_and_path(&doc, "drive-pc.quark.cn", "/1/clouddrive/file/v2/play");
        assert!(pc_hdr.contains("__pus=shared"), "pc_hdr={pc_hdr}");
        assert!(pc_hdr.contains("__puus=legacy-pc-auth"), "pc_hdr={pc_hdr}");
        assert!(pc_hdr.contains("pc_only=pc-val"), "pc_hdr={pc_hdr}");
        assert!(!pc_hdr.contains("web_only="), "drive.quark.cn cookie leaked to drive-pc: {pc_hdr}");

        assert_eq!(
            cookie_header_for_host_and_path(&doc, "evil.example", "/1/clouddrive/file/v2/play"),
            ""
        );
    }
}
