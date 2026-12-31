//! OSS multipart upload wire signing helpers (AGPL-3.0-only).

use crate::manager::{err, Result};

pub const OSS_USER_AGENT: &str = quark_core::USER_AGENT;

#[cfg(test)]
pub fn put_meta(
    mime: &str,
    date: &str,
    bucket: &str,
    key: &str,
    part: u64,
    upload_id: &str,
) -> String {
    put_meta_with_ctx(mime, date, bucket, key, part, upload_id, None)
}

pub fn put_meta_with_ctx(
    mime: &str,
    date: &str,
    bucket: &str,
    key: &str,
    part: u64,
    upload_id: &str,
    hash_context: Option<&str>,
) -> String {
    let key = key.trim_start_matches('/');
    let context = hash_context
        .map(|s| format!("x-oss-hash-ctx:{s}\n"))
        .unwrap_or_default();
    format!("PUT\n\n{mime}\n{date}\nx-oss-date:{date}\n{context}x-oss-user-agent:{OSS_USER_AGENT}\n/{bucket}/{key}?partNumber={part}&uploadId={upload_id}")
}

pub fn complete_meta(
    md5: &str,
    date: &str,
    callback: &str,
    bucket: &str,
    key: &str,
    upload_id: &str,
) -> String {
    let key = key.trim_start_matches('/');
    format!("POST\n{md5}\napplication/xml\n{date}\nx-oss-callback:{callback}\nx-oss-date:{date}\nx-oss-user-agent:{OSS_USER_AGENT}\n/{bucket}/{key}?uploadId={upload_id}")
}

pub fn xml(parts: &[(u64, String)]) -> String {
    let mut out =
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompleteMultipartUpload>\n".to_string();
    for (n, etag) in parts {
        let clean = etag.trim_matches('"');
        out += &format!("<Part>\n<PartNumber>{n}</PartNumber>\n<ETag>\"{clean}\"</ETag>\n</Part>\n");
    }
    out + "</CompleteMultipartUpload>"
}

pub fn oss_url(raw: &str, bucket: &str, key: &str) -> Result<reqwest::Url> {
    let input = if raw.contains("://") {
        raw.to_string()
    } else {
        format!("https://{raw}")
    };
    let u = reqwest::Url::parse(&input).map_err(|_| err("SERVER", "上传地址无效"))?;
    let host = u
        .host_str()
        .ok_or_else(|| err("SERVER", "上传地址缺少主机"))?;
    let host_lower = host.to_ascii_lowercase();
    let allowed_host = host_lower.ends_with(".quark.cn")
        || host_lower.ends_with(".aliyuncs.com")
        || (cfg!(test) && (host_lower == "127.0.0.1" || host_lower == "localhost"));
    if !allowed_host {
        return Err(err("SERVER", "上传地址域名不在安全白名单内"));
    }
    if !["http", "https"].contains(&u.scheme())
        || bucket.is_empty()
        || bucket.len() > 253
        || !bucket.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                && !part.starts_with('-')
                && !part.ends_with('-')
        })
        || key.is_empty()
        || key.split('/').any(|part| part == "." || part == "..")
        || u.port().is_some()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
        || u.path() != "/"
    {
        return Err(err("SERVER", "上传地址或存储桶无效"));
    }
    let mut target = reqwest::Url::parse(&format!("https://{bucket}.{host}/"))
        .map_err(|_| err("SERVER", "上传对象地址无效"))?;
    target
        .path_segments_mut()
        .map_err(|_| err("SERVER", "上传对象路径无效"))?
        .clear()
        .extend(key.trim_start_matches('/').split('/'));
    Ok(target)
}

/// Validate a pre-signed `pds_version="std"` upload URL against strict SSRF/origin rules.
/// Accepts HTTPS (or loopback HTTP in unit tests), rejects embedded credentials, fragments,
/// non-standard ports, and path traversal, and constrains hosts to Quark/Aliyun OSS origins.
pub fn validate_std_upload_url(raw: &str, allow_http_pds: bool) -> Result<reqwest::Url> {
    let raw_before_query = raw.split(['?', '#']).next().unwrap_or("");
    let raw_path = raw_before_query
        .split_once("://")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map(|(_, path)| path)
        .unwrap_or("");
    if raw_path.split('/').any(|part| {
        part == "."
            || part == ".."
            || part.eq_ignore_ascii_case("%2e")
            || part.eq_ignore_ascii_case("%2e%2e")
    }) {
        return Err(err("SERVER", "标准上传地址包含非法路径段"));
    }
    let mut url = reqwest::Url::parse(raw).map_err(|_| err("SERVER", "标准上传地址无效"))?;
    let host = url
        .host_str()
        .map(str::to_ascii_lowercase)
        .ok_or_else(|| err("SERVER", "标准上传地址缺少主机"))?;
    let is_loopback_test = cfg!(test) && (host == "127.0.0.1" || host == "localhost");
    let is_pds_host = host.ends_with(".pds.quark.cn");
    let is_allowed_host = is_pds_host
        || host.ends_with(".quark.cn")
        || host.ends_with(".aliyuncs.com")
        || is_loopback_test;
    if !is_allowed_host
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url
            .path()
            .split('/')
            .any(|part| part == "." || part == "..")
    {
        return Err(err("SERVER", "标准上传地址不在允许的对象存储域名范围内"));
    }
    if !is_loopback_test {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(err("SERVER", "标准上传地址必须使用 HTTPS"));
        }
        if let Some(port) = url.port() {
            let expected = if url.scheme() == "http" { 80 } else { 443 };
            if port != expected {
                return Err(err("SERVER", "标准上传地址包含非标准端口"));
            }
        }
        if url.scheme() == "http" && !(allow_http_pds && is_pds_host) {
            let _ = url.set_scheme("https");
            let _ = url.set_port(None);
        } else if allow_http_pds && is_pds_host && url.scheme() == "https" {
            let _ = url.set_scheme("http");
            let _ = url.set_port(None);
        }
    }
    Ok(url)
}

/// Optional HTTP/80 fast-path downgrade helper for cookie-free signed OSS data transfers ONLY
/// (`*.pds.quark.cn`). Never downgrades API endpoints, cookie-bearing `*.drive.quark.cn` URLs,
/// or URLs with custom ports/credentials.
pub fn maybe_downgrade_data_url_to_http80(url: &reqwest::Url, allow_http: bool) -> reqwest::Url {
    if !allow_http || url.scheme() != "https" {
        return url.clone();
    }
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return url.clone();
    };
    let is_cookie_free_pds = host.ends_with(".pds.quark.cn");
    if !is_cookie_free_pds || url.port().is_some() || !url.username().is_empty() || url.password().is_some() {
        return url.clone();
    }
    let mut downgraded = url.clone();
    if downgraded.set_scheme("http").is_ok() {
        let _ = downgraded.set_port(None);
        downgraded
    } else {
        url.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signed_strings_match_existing_oss_wire_contract() {
        let ua = quark_core::USER_AGENT;
        assert_eq!(OSS_USER_AGENT, ua);
        assert!(!OSS_USER_AGENT.contains("aliyun-sdk-js"));
        assert!(!OSS_USER_AGENT.contains("Chrome 98"));
        assert_eq!(
            put_meta(
                "text/plain",
                "Tue, 15 Oct 2026 00:00:00 GMT",
                "fixture-bucket",
                "fixture/key",
                2,
                "upload-id"
            ),
            format!("PUT\n\ntext/plain\nTue, 15 Oct 2026 00:00:00 GMT\nx-oss-date:Tue, 15 Oct 2026 00:00:00 GMT\nx-oss-user-agent:{ua}\n/fixture-bucket/fixture/key?partNumber=2&uploadId=upload-id")
        );
        assert_eq!(
            complete_meta("digest", "date", "callback", "bucket", "obj", "id"),
            format!("POST\ndigest\napplication/xml\ndate\nx-oss-callback:callback\nx-oss-date:date\nx-oss-user-agent:{ua}\n/bucket/obj?uploadId=id")
        );
    }

    #[test]
    fn completion_xml_keeps_part_number_order_and_quotes_etags() {
        assert_eq!(
            xml(&[(1, "aa".into()), (2, "\"bb\"".into())]),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<CompleteMultipartUpload>\n<Part>\n<PartNumber>1</PartNumber>\n<ETag>\"aa\"</ETag>\n</Part>\n<Part>\n<PartNumber>2</PartNumber>\n<ETag>\"bb\"</ETag>\n</Part>\n</CompleteMultipartUpload>"
        );
    }

    #[test]
    fn signed_upload_origin_is_constrained() {
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com", "bucket", "obj").is_ok());
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com", "dns.bucket", "obj").is_ok());
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com:443", "bucket", "obj").is_ok());
        assert!(oss_url("https://oss.example.net", "bucket", "obj").is_err());
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com:444", "bucket", "obj").is_err());
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com", "bad/bucket", "obj").is_err());
        assert!(oss_url("https://user:pass@oss-cn-hangzhou.aliyuncs.com", "bucket", "obj").is_err());
        assert!(oss_url("https://oss-cn-hangzhou.aliyuncs.com/?token=x", "bucket", "obj").is_err());
        assert_eq!(
            oss_url("oss-cn-hangzhou.aliyuncs.com", "bucket", "a/b?#%.txt")
                .unwrap()
                .as_str(),
            "https://bucket.oss-cn-hangzhou.aliyuncs.com/a/b%3F%23%25.txt"
        );
    }

    #[test]
    fn prefix_context_is_signed_in_lexicographical_lowercase_order() {
        assert_eq!(
            put_meta_with_ctx("text/plain", "date", "b", "k", 2, "u", Some("Y3R4")),
            format!("PUT\n\ntext/plain\ndate\nx-oss-date:date\nx-oss-hash-ctx:Y3R4\nx-oss-user-agent:{OSS_USER_AGENT}\n/b/k?partNumber=2&uploadId=u")
        );
    }

    #[test]
    fn std_upload_url_and_http80_downgrade_enforce_strict_origin_guards() {
        let ok = validate_std_upload_url(
            "https://ul-sz.pds.quark.cn/obj/key?partNumber=1&uploadId=u1",
            false,
        )
        .unwrap();
        assert_eq!(ok.scheme(), "https");

        // HTTP URLs on allowlisted hosts upgrade to HTTPS (clearing port 80) when allow_http_pds=false
        for raw in [
            "http://ul-sz.pds.quark.cn/obj/key?partNumber=1&uploadId=u1",
            "http://ul-sz.pds.quark.cn:80/obj/key?partNumber=1&uploadId=u1",
            "http://bucket.oss-cn-hangzhou.aliyuncs.com:80/obj/key",
            "http://up.quark.cn/obj/key",
        ] {
            let upgraded = validate_std_upload_url(raw, false).unwrap();
            assert_eq!(upgraded.scheme(), "https", "expected https upgrade for {raw}");
            assert_eq!(upgraded.port(), None, "expected port 80 cleared for {raw}");
        }

        // Non-PDS HTTP host still upgrades to HTTPS even when allow_http_pds=true
        let oss_upgraded = validate_std_upload_url(
            "http://bucket.oss-cn-hangzhou.aliyuncs.com:80/obj/key",
            true,
        )
        .unwrap();
        assert_eq!(oss_upgraded.scheme(), "https");
        assert_eq!(oss_upgraded.port(), None);

        let http_ok = validate_std_upload_url(
            "https://ul-sz.pds.quark.cn/obj/key?partNumber=1&uploadId=u1",
            true,
        )
        .unwrap();
        assert_eq!(http_ok.scheme(), "http");

        // Non-Quark / credential / traversal / custom port / non-HTTP schemes must always fail closed
        assert!(validate_std_upload_url("https://evil.example.com/key", true).is_err());
        assert!(validate_std_upload_url("http://evil.example.com/key", false).is_err());
        assert!(validate_std_upload_url("ftp://ul-sz.pds.quark.cn/key", false).is_err());
        assert!(validate_std_upload_url("https://u:p@ul-sz.pds.quark.cn/key", false).is_err());
        assert!(validate_std_upload_url("https://ul-sz.pds.quark.cn/../escape", false).is_err());
        assert!(validate_std_upload_url("https://ul-sz.pds.quark.cn:8443/key", false).is_err());
        assert!(validate_std_upload_url("http://ul-sz.pds.quark.cn:8080/key", false).is_err());

        // API hosts must NEVER downgrade to HTTP/80 even when allow_http=true
        let api = reqwest::Url::parse("https://drive-pc.quark.cn/1/clouddrive/file/download").unwrap();
        assert_eq!(maybe_downgrade_data_url_to_http80(&api, true).scheme(), "https");

        // Signed CDN data hosts downgrade only when explicitly opted in
        let cdn = reqwest::Url::parse("https://dl-pc-sz.pds.quark.cn/f?sig=1").unwrap();
        assert_eq!(maybe_downgrade_data_url_to_http80(&cdn, false).scheme(), "https");
        assert_eq!(maybe_downgrade_data_url_to_http80(&cdn, true).scheme(), "http");
    }
}
