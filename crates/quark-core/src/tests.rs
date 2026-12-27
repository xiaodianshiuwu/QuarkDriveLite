use super::*;
use crate::qr_login::qr_user_id;
#[test]
fn qr_rejects_late_response_after_refresh_or_close() {
    let tmp = tempfile::tempdir().unwrap();
    let c = Core::open_no_proxy(tmp.path()).unwrap();
    let old = c.reserve_qr_flow();
    let new = c.reserve_qr_flow();
    c.activate_qr(new, "current", json!({})).unwrap();
    assert_eq!(c.activate_qr(old, "late", json!({})).unwrap_err().code, "ABORTED");
    assert_eq!(c.lock_state().active_qr.as_ref().unwrap().flow_id, new);
    let pending = c.reserve_qr_flow();
    c.qr_cancel(&json!({"force": true}));
    assert_eq!(c.activate_qr(pending, "closed", json!({})).unwrap_err().code, "ABORTED");
    assert!(c.lock_state().active_qr.is_none());
}

#[tokio::test]
async fn verified_login_preserves_binding_and_cannot_reinstate_a_logged_out_session() {
    let tmp = tempfile::tempdir().unwrap();
    let c = Core::open_no_proxy(tmp.path()).unwrap();
    let login = || VerifiedLogin {
        generation: c.session_generation(),
        uid: "fixture-user".to_owned(),
        cookies: json!([{"name":"fixture","value":"test","domain":"quark.cn"}]),
    };
    c.commit_login(login()).unwrap();
    let binding = c.account_key().unwrap();
    assert!(c.verify_and_replace_cookies(json!([])).await.is_err());
    assert_eq!(c.account_key().unwrap(), binding);
    c.commit_login(login()).unwrap();
    assert_eq!(c.account_key().unwrap(), binding);
    let pending = login();
    c.call("auth.logout", Value::Null).await.unwrap();
    assert_eq!(c.commit_login(pending).unwrap_err().code, "ABORTED");
    assert!(c.account_key().is_none());
}

#[tokio::test]
async fn login_binding_survives_restart_and_rotation_but_never_a_new_login() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    let cookies = json!([{"name":"fixture","value":"synthetic","domain":"quark.cn"}]);
    core.replace_cookies(cookies.clone()).unwrap();
    let first = core.account_key().unwrap();
    let generation = core.session_generation();
    core.update_in_session(generation, |doc| {
        let _ = session::merge_set_cookie(
            doc,
            &["fixture=rotated; Domain=quark.cn; Path=/".into()],
            "/1/clouddrive/config",
        );
    })
    .unwrap();
    assert_eq!(
        Core::open(dir.path()).unwrap().account_key(),
        Some(first.clone())
    );
    core.replace_cookies(cookies).unwrap();
    assert_ne!(core.account_key(), Some(first));
    core.call("auth.logout", Value::Null).await.unwrap();
    assert_eq!(core.account_key(), None);
}
#[test]
fn parse_member_quota_handles_ints_strings_floats_and_nested_fields() {
    let q = parse_member_quota(&json!({
        "data": { "total_capacity": 6597216567296_i64, "use_capacity": 4120287501079_i64 }
    }));
    assert_eq!(q["total"], 6597216567296_i64);
    assert_eq!(q["used"], 4120287501079_i64);
    assert_eq!(q["free"], 2476929066217_i64);

    let q_str = parse_member_quota(&json!({
        "data": { "total_capacity": "10737418240", "use_capacity": 2147483648.0 }
    }));
    assert_eq!(q_str["total"], 10737418240_i64);
    assert_eq!(q_str["used"], 2147483648_i64);
    assert_eq!(q_str["free"], 8589934592_i64);

    let q_empty = parse_member_quota(&json!({"data": {}}));
    assert_eq!(q_empty["total"], -1);
    assert_eq!(q_empty["free"], -1);
}
#[test]
fn api_url_rejects_credential_exfiltration_and_preserves_protocol() {
    for path in [
        "https://evil.example/1/clouddrive/config",
        "//evil.example/1/clouddrive/config",
        "http://drive-pc.quark.cn/1/clouddrive/config",
        "/else",
    ] {
        assert_eq!(api_url(path, &[]).unwrap_err().code, "FORBIDDEN");
    }
    let url = api_url("/1/clouddrive/file/search", &[("q", "A & B".into())]).unwrap();
    let query = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(query.get("uc_param_str").unwrap(), UC_PARAMS);
    assert_eq!(query.get("q").unwrap(), "A & B");
    assert!(!query.get("device_model").unwrap().is_empty());
}
#[test]
fn capacity_is_not_rate_limit_and_unknown_code_is_not_success() {
    let err=envelope_error(400,&json!({"status":400,"code":32003,"message":"capacity limit[{0}]","metadata":{"missing_capacity":100}})).unwrap();
    assert_eq!(err.code, "NO_SPACE");
    assert_eq!(
        envelope_error(429, &json!({"code":32003})).unwrap().code,
        "RATE_LIMIT"
    );
    assert_eq!(
        envelope_error(200, &json!({"code":99999})).unwrap().code,
        "UNKNOWN"
    );
    assert_eq!(
        envelope_error(400, &json!({"code":27001})).unwrap().code,
        "ARCHIVE_NEED_PWD"
    );
    assert_eq!(
        envelope_error(400, &json!({"code":27002})).unwrap().code,
        "ARCHIVE_PWD_ERROR"
    );
    assert_eq!(
        envelope_error(400, &json!({"code":23008})).unwrap().code,
        "CONFLICT"
    );
    assert_eq!(
        envelope_error(400, &json!({"code":26104})).unwrap().code,
        "ARCHIVE_TOO_MANY_FILES"
    );
    assert_eq!(
        envelope_error(400, &json!({"code":32020})).unwrap().code,
        "FORBIDDEN"
    );
    let illegal = envelope_error(400, &json!({"code":22001,"status":400})).unwrap();
    assert_eq!(illegal.code, "FORBIDDEN");
    assert_eq!(illegal.biz_code, Some(22001));
    let deleted = envelope_error(400, &json!({"code":23004,"status":400})).unwrap();
    assert_eq!(deleted.code, "NOT_FOUND");
    assert_eq!(deleted.biz_code, Some(23004));
}
#[tokio::test]
async fn settings_are_durable_and_corruption_never_overwritten() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    core.call("settings.set", json!({"theme":"dark","downloadParallel":7}))
        .await
        .unwrap();
    drop(core);
    let core = Core::open(dir.path()).unwrap();
    assert_eq!(core.settings()["theme"], "dark");
    assert_eq!(core.settings()["downloadParallel"], 7);
    let file = dir.path().join("session.bin");
    let mut raw = std::fs::read(&file).unwrap();
    assert!(raw.starts_with(b"QCK2"));
    raw[20] ^= 1;
    std::fs::write(&file, &raw).unwrap();
    assert!(Core::open(dir.path()).is_err());
    assert_eq!(std::fs::read(file).unwrap(), raw);
}
#[tokio::test]
async fn failed_persistence_does_not_publish_new_settings() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    let before = core.settings();
    std::fs::create_dir(dir.path().join("session.key")).unwrap();
    assert!(core
        .call("settings.set", json!({"theme":"dark"}))
        .await
        .is_err());
    assert_eq!(core.settings(), before);
}
#[tokio::test]
async fn guest_file_operations_fail_without_network() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    assert_eq!(
        core.call("fs.list", json!({})).await.unwrap_err().code,
        "NEED_LOGIN"
    );
}
#[test]
fn malformed_envelopes_and_reflected_credentials_never_become_success_or_error_text() {
    for value in [
        json!([]),
        json!({"code":"denied"}),
        json!({"code":false}),
        json!({"status":"broken"}),
    ] {
        assert!(envelope_error(200, &value).is_some());
    }
    assert!(envelope_error(302, &json!({"code":0})).is_some());
    assert!(envelope_error(200, &json!({"status":200,"code":"0"})).is_none());
    let err = envelope_error(403, &json!({"code":31002,"message":"错误 Cookie=session-secret https://cdn.example/?token=secret"})).unwrap();
    assert!(!err.message.contains("session-secret"));
    assert!(!err.message.contains("token="));
}

#[tokio::test]
async fn background_metadata_timeout_is_configurable_and_bounds_the_response_body() {
    use std::{io::{Read, Write}, net::TcpListener};

    let dir = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(dir.path()).unwrap();
    core.replace_cookies(json!([{"name":"fixture","value":"local-only","domain":"quark.cn"}])).unwrap();
    let generation = core.session_generation();
    let background = json!({"background":true});
    assert_eq!(core.metadata_timeout(&background), Some(Duration::from_secs(10)));
    assert_eq!(core.metadata_timeout(&Value::Null), None);
    core.call("settings.set", json!({"backgroundMetadataTimeoutSeconds":0})).await.unwrap();
    assert_eq!(core.metadata_timeout(&background), None);

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!("http://{}/1/clouddrive/member", listener.local_addr().unwrap())).unwrap();
    let worker = std::thread::spawn(move || {
        for (response, delay_ms) in [
            (b"HTTP/1.1 200 OK\r\nContent-Length: 64\r\nConnection: close\r\n\r\n{".as_slice(), 300),
            (b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 10\r\nConnection: close\r\n\r\n<html>busy".as_slice(), 0),
        ] {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).unwrap() > 0);
            socket.write_all(response).unwrap();
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    });
    let error = core.request_once(generation, Method::GET, url.clone(), None, Duration::from_millis(100))
        .await.unwrap_err();
    assert_eq!(error.code, "TIMEOUT");
    assert_eq!(error.http_status, Some(200));
    let error = core.request_once(generation, Method::POST, url, None, Duration::from_secs(2))
        .await.unwrap_err();
    assert_eq!(error.code, "SERVER");
    assert_eq!(error.http_status, Some(503));
    worker.join().unwrap();
}

#[tokio::test]
async fn overlapping_member_reads_share_one_request_without_crossing_accounts() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    let generation = core.session_generation();
    let (started, waiting) = tokio::sync::oneshot::channel();
    let (release, blocked) = tokio::sync::oneshot::channel();
    let first = core.share_member_request(generation, true, async || {
        started.send(()).unwrap();
        blocked.await.unwrap();
        Ok(json!({"value": "old"}))
    });
    let reads = async {
        waiting.await.unwrap();
        let second = core.share_member_request(generation, true, async || {
            panic!("overlapping callers must share the original request")
        });
        let switch = async {
            // A manual read need not wait for the automatic read's time budget.
            let manual = core.share_member_request(generation, false, async || Ok(json!("manual")));
            assert_eq!(manual.await.unwrap(), json!("manual"));
            core.call("auth.logout", Value::Null).await.unwrap();
            let new_generation = core.session_generation();
            let new = core.share_member_request(new_generation, true, async || Ok(json!("new")));
            assert_eq!(new.await.unwrap(), json!("new"));
            release.send(()).unwrap();
        };
        tokio::join!(second, switch).0
    };
    let (first, second) = tokio::join!(first, reads);
    assert_eq!(first.unwrap_err().code, "ABORTED");
    assert_eq!(second.unwrap_err().code, "ABORTED");

    let generation = core.session_generation();
    let retry = core.share_member_request(generation, true, async || Ok(json!("fresh")));
    assert_eq!(retry.await.unwrap(), json!("fresh"));
}

#[tokio::test]
async fn account_generation_is_durable_on_success_and_isolates_stale_updates() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open(dir.path()).unwrap();
    assert_eq!(core.account_key(), None);
    core.replace_cookies(json!([{"name":"test_only", "value":"first", "domain":"quark.cn"}]))
        .unwrap();
    let generation = core.session_generation();
    let binding = core.account_key();
    core.update_in_session(generation, |doc| doc["account"] = json!({"userId":"123"}))
        .unwrap();
    assert_eq!(core.account_key(), binding);
    assert!(core
        .replace_cookies(json!([{"name":"bad", "value":"none", "domain":"attacker.example"}]))
        .is_err());
    assert_eq!(core.session_generation(), generation);
    assert_eq!(core.account_key(), binding);
    core.call("auth.logout", Value::Null).await.unwrap();
    assert_eq!(core.account_key(), None);
    assert_eq!(core.ensure_session(generation).unwrap_err().code, "ABORTED");
    assert_eq!(
        core.update_in_session(generation, |doc| doc["expired"] = json!(true))
            .unwrap_err()
            .code,
        "ABORTED"
    );
    assert_eq!(core.call_status()["expired"], false);
    let restored = Core::open(dir.path()).unwrap();
    assert_eq!(restored.call_status()["loggedIn"], false);
}

#[tokio::test]
async fn scoped_download_rejection_cannot_replace_or_expire_drive_login() {
    use std::{io::{Read, Write}, net::TcpListener};

    let dir = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(dir.path()).unwrap();
    core.replace_cookies(json!([{"name":"__pus","value":"drive","domain":"quark.cn"}])).unwrap();
    core.set_settings(json!({"downloadChannel":"fast"})).unwrap();
    let generation = core.session_generation();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = Url::parse(&format!(
        "http://{}/1/clouddrive/file/download", listener.local_addr().unwrap()
    )).unwrap();
    let worker = std::thread::spawn(move || {
        for status in ["200 OK", "401 Unauthorized", "401 Unauthorized"] {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
            let mut request = [0; 4096];
            assert!(socket.read(&mut request).unwrap() > 0);
            let body = r#"{"status":401,"code":31004}"#;
            write!(socket, "HTTP/1.1 {status}\r\nSet-Cookie: __pus=stale; Domain=.quark.cn; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    for scoped in [true, true, false] {
        let body = if scoped { json!({"token":"fixture"}) } else { json!({}) };
        let error = core.request_once(generation, Method::POST, url.clone(), Some(&body),
            Duration::from_secs(3)).await.unwrap_err();
        if scoped {
            assert_eq!(core.cookie_header(), "__pus=drive");
            assert_eq!(error.code, "FORBIDDEN");
            assert_eq!(core.call_status()["fastSelected"], true);
            let restored = Core::open_no_proxy(dir.path()).unwrap();
            assert_eq!(restored.cookie_header(), "__pus=drive");
            assert_eq!(restored.call_status()["loggedIn"], true);
        } else {
            assert_eq!(error.code, "NEED_LOGIN");
            assert_eq!(core.call_status()["expired"], true);
        }
    }
    worker.join().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn delayed_old_account_response_cannot_rotate_or_expire_new_account() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::mpsc,
    };
    for with_rotation in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut core = Core::open(dir.path()).unwrap();
        Arc::get_mut(&mut core.inner).unwrap().client =
            Client::builder().no_proxy().build().unwrap();
        core.replace_cookies(json!([{"name":"test_only", "value":"old", "domain":"quark.cn"}]))
            .unwrap();
        let generation = core.session_generation();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = server.local_addr().unwrap();
        let (arrived_tx, arrived_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut request = Vec::new();
            let mut buffer = [0; 1024];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let count = stream.read(&mut buffer).unwrap();
                assert_ne!(count, 0);
                request.extend_from_slice(&buffer[..count]);
            }
            assert!(String::from_utf8_lossy(&request).contains("test_only=old"));
            arrived_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            let body = r#"{"status":401,"code":31001}"#;
            let cookie = if with_rotation {
                "Set-Cookie: test_only=stale; Domain=.quark.cn; Path=/\r\n"
            } else {
                ""
            };
            let response = format!("HTTP/1.1 401 Unauthorized\r\n{cookie}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            stream.write_all(response.as_bytes()).unwrap();
        });
        let request_core = core.clone();
        let future = tokio::spawn(async move {
            let url = Url::parse(&format!("http://{address}/1/clouddrive/config")).unwrap();
            // The production public methods only permit the fixed HTTPS origin.
            // This private request function is invoked against loopback for testing.
            request_core
                .request_once(generation, Method::GET, url, None, Duration::from_secs(30))
                .await
        });
        tokio::task::spawn_blocking(move || {
            arrived_rx.recv_timeout(Duration::from_secs(5)).unwrap()
        })
        .await
        .unwrap();
        core.replace_cookies(json!([{"name":"test_only", "value":"new", "domain":"quark.cn"}]))
            .unwrap();
        release_tx.send(()).unwrap();
        assert_eq!(future.await.unwrap().unwrap_err().code, "ABORTED");
        thread.join().unwrap();
        assert_eq!(core.cookie_header(), "test_only=new");
        assert_eq!(core.call_status()["expired"], false);
    }
}

#[test]
fn envelope_error_maps_specific_biz_codes_before_generic_http_fallbacks() {
    assert_eq!(
        envelope_error(403, &json!({"status": 403, "code": 43004}))
            .unwrap()
            .code,
        "INVALID_ARG"
    );
    assert_eq!(
        envelope_error(403, &json!({"status": 403, "code": 33401}))
            .unwrap()
            .code,
        "COUPON_UNQUALIFIED"
    );
    assert_eq!(
        envelope_error(400, &json!({"status": 400, "code": 33303}))
            .unwrap()
            .code,
        "COUPON_UNQUALIFIED"
    );
    assert_eq!(
        envelope_error(400, &json!({"status": 400, "code": 33404}))
            .unwrap()
            .code,
        "COUPON_EXPIRED"
    );
    assert_eq!(
        envelope_error(400, &json!({"status": 400, "code": 14002}))
            .unwrap()
            .code,
        "SERVER"
    );
    assert_eq!(
        envelope_error(412, &json!({"status": 412, "code": 0}))
            .unwrap()
            .code,
        "RATE_LIMIT"
    );
}

#[test]
fn keepalive_scheduler_and_coupon_heuristic_behave_as_expected() {
    let sched = KeepaliveScheduler::new();
    let now = 1_800_000_000_000_i64;
    assert!(sched.should_run(now, None));
    assert!(worth_consuming_coupon(100 * 1024 * 1024, "NORMAL"));
    assert!(!worth_consuming_coupon(10 * 1024 * 1024, "NORMAL"));
    assert!(!worth_consuming_coupon(100 * 1024 * 1024, "SUPER_VIP"));
}

#[tokio::test]
async fn one_login_is_enough_and_fast_selection_is_bound_to_the_user() {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(tmp.path()).unwrap();
    let login = |uid: &str| VerifiedLogin {
        generation: core.session_generation(),
        cookies: json!([{"name":"__pus","value":"fixture","domain":"quark.cn","path":"/"}]),
        uid: uid.to_owned(),
    };
    let url = Url::parse("https://pan.quark.cn/desktop/account/userinfo").unwrap();
    assert!(core.set_settings(json!({"downloadChannel":"fast"})).is_err());
    core.commit_login(login("42")).unwrap();
    assert_eq!(core.settings()["downloadChannel"], "standard");
    assert_eq!(core.call_status()["fastCredReady"], true);
    core.set_settings(json!({"downloadChannel":"fast"})).unwrap();
    let old = core.session_generation();
    assert!(core.shared_cookie_in_session(old, &url).is_some());
    assert!(core.shared_cookie_in_session(old, &Url::parse("https://example.org/").unwrap()).is_none());
    core.commit_login(login("42")).unwrap();
    assert!(core.shared_cookie_in_session(old, &url).is_none());
    assert_eq!(core.settings()["downloadChannel"], "fast");
    assert_eq!(Core::open_no_proxy(tmp.path()).unwrap().settings()["downloadChannel"], "fast");
    core.commit_login(login("77")).unwrap();
    assert_eq!(core.settings()["downloadChannel"], "standard");
    let stale = json!({"downloadChannel":"fast","channelGeneration":old});
    assert_eq!(core.set_settings(stale).unwrap_err().code, "ABORTED");
    core.set_settings(json!({"downloadChannel":"fast"})).unwrap();
    core.commit_login(login("")).unwrap();
    assert_eq!(core.settings()["downloadChannel"], "standard");
    core.set_settings(json!({"downloadChannel":"fast"})).unwrap();
    core.call("auth.logout", Value::Null).await.unwrap();
    assert_eq!(core.call_status()["fastCredReady"], false);
    assert_eq!(core.settings()["downloadChannel"], "standard");
}

#[test]
fn legacy_rejection_does_not_disable_the_drive_login_or_trigger_a_send() {
    let tmp = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(tmp.path()).unwrap();
    core.replace_cookies(json!([{"name":"__pus","value":"test","domain":"quark.cn"}])).unwrap();
    core.update_state(None, false, |doc| {
        doc["settings"]["downloadChannel"] = json!("fast");
        doc["auxAuth"] = json!({"reauthRequired":true, "ticket":"obsolete"});
    }).unwrap();
    let restored = Core::open_no_proxy(tmp.path()).unwrap();
    let status = restored.call_status();
    assert_eq!(status["loggedIn"], true);
    assert_eq!(status["fastReauthRequired"], false);
    assert_eq!(status["fastSelected"], false);
    assert_eq!(restored.settings()["downloadChannel"], "standard");
    assert!(store::LocalStore::open(tmp.path()).unwrap().1.get("auxAuth").is_none());
}

#[test]
fn split_sessions_and_untrusted_identity_are_not_interchangeable() {
    let mut doc = json!({"cookies":[{"name":"__pus","value":"fixture","domain":"quark.cn"}]});
    let profile = Url::parse(BROWSER_PROFILE_URL).unwrap();
    assert!(session::shared_login_header(&doc, &profile).is_some());
    doc["cookies"].as_array_mut().unwrap().push(json!({"name":"__pus","value":"other","domain":"pan.quark.cn"}));
    assert!(session::shared_login_header(&doc, &profile).is_none());
    assert!(server_uid(&json!({"data":{}, "cookies":[{"name":"__uid","value":"42"}]})).is_empty());
    assert_eq!(qr_user_id(&json!({"data":{"uid":42}}), &json!({})).unwrap(), "42");
    assert!(qr_user_id(&json!({"data":{"uid":42}}), &json!({"data":{"user_id":"other"}})).is_err());
}

#[test]
fn qr_cookie_jar_and_same_user_binding_reuse_work() {
    let mut jar = json!({ "cookies": [] });
    session::merge_set_cookie_for_host(
        &mut jar,
        &[
            "_UP_F7E_8D_=uop-tok; Domain=.quark.cn; Path=/; HttpOnly".into(),
            "_UP_28A_52_=532; Path=/".into(),
        ],
        "uop.quark.cn",
        "/cas/ajax/getTokenForQrcodeLogin",
        false,
    );
    // Domainless pan.quark.cn critical auth cookie must reach drive-pc.quark.cn
    session::merge_set_cookie_for_host(
        &mut jar,
        &[
            "__pus=pus-val; Path=/; HttpOnly".into(),
            "ctoken=pan-only; Path=/".into(),
        ],
        "pan.quark.cn",
        "/account/info",
        true,
    );
    let drive_hdr = session::cookie_header(&jar);
    assert!(drive_hdr.contains("__pus=pus-val"), "drive_hdr={drive_hdr}");
    assert!(drive_hdr.contains("_UP_F7E_8D_=uop-tok"), "drive_hdr={drive_hdr}");
    assert!(!drive_hdr.contains("_UP_28A_52_"), "uop host-only leaked: {drive_hdr}");
    assert!(!drive_hdr.contains("ctoken="), "pan host-only leaked: {drive_hdr}");

    // 1. Domainless & explicit pan.quark.cn/.pan.quark.cn auth cookies must widen to quark.cn Path=/
    let mut jar_explicit = json!({ "cookies": [] });
    session::merge_set_cookie_for_host(
        &mut jar_explicit,
        &[
            "__pus=pus-dom; Domain=pan.quark.cn; Path=/; HttpOnly".into(),
            "__uus=uus-dom; Domain=.pan.quark.cn; Path=/account; HttpOnly".into(),
            "__puus=puus-dom; Domain=pan.quark.cn; HttpOnly".into(),
            "__kps=kps-dom; Domain=.pan.quark.cn".into(),
            "__uid=uid-dom; Path=/account/info".into(),
            "ctoken=pan-secret; Domain=pan.quark.cn; Path=/".into(),
        ],
        "pan.quark.cn",
        "/account/info",
        true,
    );
    let cfg_hdr = session::cookie_header_for_path(&jar_explicit, "/1/clouddrive/config");
    assert!(cfg_hdr.contains("__pus=pus-dom"), "cfg_hdr={cfg_hdr}");
    assert!(cfg_hdr.contains("__uus=uus-dom"), "cfg_hdr={cfg_hdr}");
    assert!(cfg_hdr.contains("__puus=puus-dom"), "cfg_hdr={cfg_hdr}");
    assert!(cfg_hdr.contains("__kps=kps-dom"), "cfg_hdr={cfg_hdr}");
    assert!(cfg_hdr.contains("__uid=uid-dom"), "cfg_hdr={cfg_hdr}");
    assert!(!cfg_hdr.contains("ctoken="), "pan ctoken leaked: {cfg_hdr}");

    // 2. Deletion Set-Cookie scoped to Domain=pan.quark.cn must NEVER remove a live .quark.cn cookie
    session::merge_set_cookie_for_host(
        &mut jar_explicit,
        &[
            "__pus=; Domain=pan.quark.cn; Path=/; Max-Age=0".into(),
            "__uus=deleted; Domain=.pan.quark.cn; Path=/; Max-Age=0".into(),
        ],
        "pan.quark.cn",
        "/account/info",
        true,
    );
    let after_del = session::cookie_header_for_path(&jar_explicit, "/1/clouddrive/config");
    assert!(after_del.contains("__pus=pus-dom"), "live __pus wiped: {after_del}");
    assert!(after_del.contains("__uus=uus-dom"), "live __uus wiped: {after_del}");

    // 3. Zero-PII cookie summary must only emit names/attributes, never secret values
    let summary = session::summarize_set_cookie_names(&[
        "__pus=TOP_SECRET_VALUE; Domain=pan.quark.cn; Path=/; HttpOnly".into(),
        "ctoken=PAN_SECRET; Path=/".into(),
    ]);
    let joined = summary.join(",");
    assert!(joined.contains("__pus(dom=pan.quark.cn,path=/)"), "joined={joined}");
    assert!(!joined.contains("TOP_SECRET_VALUE") && !joined.contains("PAN_SECRET"));

    let mut doc = json!({});
    let b1 = reuse_or_mint_binding(&mut doc, "uid-100");
    let b2 = reuse_or_mint_binding(&mut doc, "uid-100");
    let b_other = reuse_or_mint_binding(&mut doc, "uid-200");
    assert_eq!(b1, b2);
    assert_ne!(b1, b_other);
}

#[tokio::test]
async fn stale_write_generation_is_rejected_before_any_cloud_request() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(dir.path()).unwrap();
    let old = core.session_generation();
    core.call("auth.logout", Value::Null).await.unwrap();
    for method in [
        "fs.mkdir", "fs.rename", "fs.copy", "fs.move", "fs.remove",
        "fs.revertRevision", "recycle.remove", "recycle.recover", "coupon.consume",
    ] {
        let args = json!({"_expectedSessionGeneration":old});
        assert_eq!(core.call(method, args).await.unwrap_err().code, "ABORTED", "{method}");
    }
}
