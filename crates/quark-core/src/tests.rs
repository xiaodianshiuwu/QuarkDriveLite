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
        "fs.library", "preview.open", "auth.quota", "auth.getUserInfo", "coupon.check",
        "settings.set",
    ] {
        let args = json!({"_expectedSessionGeneration":old});
        assert_eq!(core.call(method, args).await.unwrap_err().code, "ABORTED", "{method}");
    }
}

pub(crate) struct MockRequest {
    pub(crate) method: String,
    pub(crate) target: String,
    pub(crate) body: String,
}

pub(crate) struct MockResponse {
    pub(crate) status: u16,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl MockResponse {
    pub(crate) fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type".into(), "application/json".into())],
            body: serde_json::to_vec(&value).unwrap(),
        }
    }
}

pub(crate) struct MockHttpServer {
    pub(crate) origin: String,
    handle: Option<std::thread::JoinHandle<()>>,
    stop: Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for MockHttpServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Ok(addr) = self.origin.trim_start_matches("http://").parse::<std::net::SocketAddr>() {
            let _ = std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(50));
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl MockHttpServer {
    pub(crate) fn spawn<F>(handler: F) -> Self
    where
        F: Fn(MockRequest) -> MockResponse + Send + Sync + 'static,
    {
        use std::{
            io::{Read, Write},
            net::TcpListener,
            sync::atomic::{AtomicBool, Ordering},
        };
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = stop.clone();
        let handler = Arc::new(handler);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if stop_bg.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let header_end = loop {
                        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break pos + 4;
                        }
                        let Ok(n) = stream.read(&mut buf) else { return };
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                    };
                    let head_str = String::from_utf8_lossy(&raw[..header_end]).to_string();
                    let mut lines = head_str.lines();
                    let first = lines.next().unwrap_or("");
                    let mut parts = first.split_whitespace();
                    let method = parts.next().unwrap_or("GET").to_owned();
                    let target = parts.next().unwrap_or("/").to_owned();
                    let mut content_len = 0usize;
                    for line in lines {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                    let mut body_bytes = raw[header_end..].to_vec();
                    while body_bytes.len() < content_len {
                        let Ok(n) = stream.read(&mut buf) else { break };
                        if n == 0 {
                            break;
                        }
                        body_bytes.extend_from_slice(&buf[..n]);
                    }
                    body_bytes.truncate(content_len);
                    let resp = handler(MockRequest {
                        method,
                        target,
                        body: String::from_utf8_lossy(&body_bytes).into_owned(),
                    });
                    let reason = match resp.status {
                        200 => "OK",
                        206 => "Partial Content",
                        400 => "Bad Request",
                        401 => "Unauthorized",
                        403 => "Forbidden",
                        404 => "Not Found",
                        500 => "Internal Server Error",
                        503 => "Service Unavailable",
                        _ => "Status",
                    };
                    let mut out = format!(
                        "HTTP/1.1 {} {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        resp.status,
                        reason,
                        resp.body.len()
                    );
                    for (k, v) in resp.headers {
                        out.push_str(&format!("{k}: {v}\r\n"));
                    }
                    out.push_str("\r\n");
                    let _ = stream.write_all(out.as_bytes());
                    let _ = stream.write_all(&resp.body);
                });
            }
        });
        Self {
            origin: format!("http://{addr}"),
            handle: Some(handle),
            stop,
        }
    }
}

fn authed_core(dir: &Path, origin: &str) -> Core {
    let core = Core::open_with_api_origin(dir, origin.to_owned()).unwrap();
    core.set_settings(features::preset("advanced").unwrap()).unwrap();
    core.replace_cookies(json!([{"name":"__pus","value":"synthetic","domain":"quark.cn","path":"/"}]))
        .unwrap();
    core
}

#[test]
fn d02_api_url_allows_only_verified_v2_advanced_sort() {
    let ok = api_url("/2/clouddrive/file/advanced_sort", &[("kkkk", "1".into())]).unwrap();
    assert_eq!(ok.path(), "/2/clouddrive/file/advanced_sort");
    for bad in [
        "/2/clouddrive/file/sort",
        "/2/clouddrive/file/advanced_sort/extra",
        "/2/clouddrive/file/advanced_sort/../other",
        "/1/clouddrive/../../2/clouddrive/other",
        "https://evil.example/2/clouddrive/file/advanced_sort",
        "//evil.example/2/clouddrive/file/advanced_sort",
    ] {
        assert_eq!(
            api_url(bad, &[]).unwrap_err().code,
            "FORBIDDEN",
            "must reject {bad}"
        );
    }
}

#[tokio::test]
async fn d02_starred_and_v01_deep_recycle_hit_verified_endpoints_and_params() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_bg = seen.clone();
    let srv = MockHttpServer::spawn(move |req| {
        seen_bg.lock().unwrap().push((req.method.clone(), req.target.clone()));
        if req.target.starts_with("/2/clouddrive/file/advanced_sort") {
            return MockResponse::json(
                200,
                json!({
                    "code": 0,
                    "data": {"list": [{"fid": "star-1", "file_name": "fav.txt", "file_type": 1, "size": 12}]},
                    "metadata": {"_total": 1, "_size": 40, "_count": 1}
                }),
            );
        }
        if req.target.starts_with("/1/clouddrive/file/deep_recycle/list") {
            return MockResponse::json(
                200,
                json!({
                    "code": 0,
                    "data": {
                        "list": [{"fid": "dr-1", "record_id": "rec-1", "file_name": "old.bin", "file_type": 1, "size": 5, "move_deep_recycle_at": 1700000000000_i64}],
                        "deep_recycle_stat": {"deep_recycle_count": 1}
                    },
                    "metadata": {"_total": 1, "_size": 40, "_count": 1}
                }),
            );
        }
        if req.target.starts_with("/1/clouddrive/customize_setting") {
            return MockResponse::json(200, json!({"code": 0, "data": {"recycle": {"config_entries": []}}}));
        }
        MockResponse::json(404, json!({"code": 404}))
    });
    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    let starred = core.call("fs.library", json!({"action": "starred"})).await.unwrap();
    assert_eq!(starred["list"].as_array().unwrap().len(), 1);
    assert_eq!(starred["list"][0]["fid"], "star-1");

    let deep = core.call("fs.library", json!({"action": "deepRecycle"})).await.unwrap();
    assert_eq!(deep["list"][0]["recordId"], "rec-1");
    assert_eq!(deep["total"], 1);

    let reqs = seen.lock().unwrap().clone();
    assert!(reqs.iter().any(|(m, t)| m == "POST" && t.starts_with("/2/clouddrive/file/advanced_sort")));
    let deep_req = reqs
        .iter()
        .find(|(_, t)| t.starts_with("/1/clouddrive/file/deep_recycle/list"))
        .expect("deepRecycle request");
    assert!(deep_req.1.contains("_sort=move_deep_recycle_at%3Adesc"), "target={}", deep_req.1);
    assert!(deep_req.1.contains("_fetch_total=1"), "target={}", deep_req.1);
    assert!(!deep_req.1.contains("sort=move_recycle_at"), "target={}", deep_req.1);
}

#[tokio::test]
async fn d03_batch_ops_chunk_without_silent_truncation_and_share_create_rejects_over_500() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let req_sizes = Arc::new(Mutex::new(Vec::<(String, usize)>::new()));
    let fail_star_call = Arc::new(AtomicUsize::new(0));
    let req_sizes_bg = req_sizes.clone();
    let fail_star_bg = fail_star_call.clone();

    let srv = MockHttpServer::spawn(move |req| {
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        let path = req.target.split('?').next().unwrap_or("").to_owned();
        if path == "/1/clouddrive/file/label/add" {
            let n = body["fids"].as_array().map(|a| a.len()).unwrap_or(0);
            req_sizes_bg.lock().unwrap().push((path, n));
            let call = fail_star_bg.fetch_add(1, Ordering::SeqCst);
            if call == 3 {
                // Fail 2nd chunk of the 1001-item test
                return MockResponse::json(500, json!({"code": 500, "status": 500}));
            }
            return MockResponse::json(200, json!({"code": 0, "data": {}}));
        }
        if path == "/1/clouddrive/share/delete" {
            let n = body["share_ids"].as_array().map(|a| a.len()).unwrap_or(0);
            req_sizes_bg.lock().unwrap().push((path, n));
            return MockResponse::json(200, json!({"code": 0, "data": {}}));
        }
        if path == "/1/clouddrive/file/deep_recycle/recover" {
            let n = body["record_list"].as_array().map(|a| a.len()).unwrap_or(0);
            req_sizes_bg.lock().unwrap().push((path.clone(), n));
            return MockResponse::json(200, json!({"code": 0, "data": {"task_id": format!("dr-{n}")}}));
        }
        if path == "/1/clouddrive/file/delete" {
            let n = body["filelist"].as_array().map(|a| a.len()).unwrap_or(0);
            req_sizes_bg.lock().unwrap().push((path.clone(), n));
            return MockResponse::json(200, json!({"code": 0, "data": {"task_id": format!("rm-{n}")}}));
        }
        if path == "/1/clouddrive/secret/file/move" {
            let n = body["filelist"].as_array().map(|a| a.len()).unwrap_or(0);
            req_sizes_bg.lock().unwrap().push((path.clone(), n));
            return MockResponse::json(200, json!({"code": 0, "data": {"task_id": format!("sm-{n}")}}));
        }
        MockResponse::json(404, json!({"code": 404}))
    });

    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    // 501 star items -> 2 chunks (500 + 1), all 501 succeed
    let fids_501: Vec<String> = (0..501).map(|i| format!("f{i}")).collect();
    let star_ok = core
        .call("fs.library", json!({"action": "star", "fids": fids_501}))
        .await
        .unwrap();
    assert_eq!(star_ok["ok"], true);
    assert_eq!(star_ok["count"], 501);
    assert_eq!(star_ok["succeededFids"].as_array().unwrap().len(), 501);

    // 1001 star items where 2nd chunk fails -> partial partition 500 + 500 + 1 = 1001
    let fids_1001: Vec<String> = (0..1001).map(|i| format!("g{i}")).collect();
    let star_partial = core
        .call("fs.library", json!({"action": "star", "fids": fids_1001}))
        .await
        .unwrap();
    assert_eq!(star_partial["ok"], false);
    assert_eq!(star_partial["partial"], true);
    assert_eq!(star_partial["succeededFids"].as_array().unwrap().len(), 500);
    assert_eq!(star_partial["failedFids"].as_array().unwrap().len(), 500);
    assert_eq!(star_partial["unprocessedFids"].as_array().unwrap().len(), 1);

    // shareCreate with 501 items must reject explicitly BEFORE any HTTP request
    let share_err = core
        .call("fs.library", json!({"action": "shareCreate", "fids": fids_501}))
        .await
        .unwrap_err();
    assert_eq!(share_err.code, "INVALID_ARG");

    // shareDelete with 201 items -> chunks into 200 + 1
    let sids_201: Vec<String> = (0..201).map(|i| format!("s{i}")).collect();
    let sdel = core
        .call("fs.library", json!({"action": "shareDelete", "shareIds": sids_201}))
        .await
        .unwrap();
    assert_eq!(sdel["ok"], true);
    assert_eq!(sdel["deleted"], 201);

    // deepRecycleRecover with 501 items -> chunks 500 + 1 and aggregates BOTH taskIds
    let rids_501: Vec<String> = (0..501).map(|i| format!("r{i}")).collect();
    let rec = core
        .call("fs.library", json!({"action": "deepRecycleRecover", "recordIds": rids_501}))
        .await
        .unwrap();
    assert_eq!(rec["ok"], true);
    assert_eq!(rec["done"], false);
    assert_eq!(rec["taskIds"], json!(["dr-500", "dr-1"]));

    // fs.remove with 501 items -> chunks 500 + 1 and aggregates BOTH taskIds
    let rm = core
        .call("fs.remove", json!({"fids": fids_501}))
        .await
        .unwrap();
    assert_eq!(rm["done"], false);
    assert_eq!(rm["taskIds"], json!(["rm-500", "rm-1"]));

    // secret.move with 501 items -> chunks 500 + 1 and aggregates BOTH taskIds
    let sm = core
        .call("secret.move", json!({"fids": fids_501, "direction": "in"}))
        .await
        .unwrap();
    assert_eq!(sm["ok"], true);
    assert_eq!(sm["taskIds"], json!(["sm-500", "sm-1"]));

    let log = req_sizes.lock().unwrap().clone();
    assert!(log.contains(&("/1/clouddrive/share/delete".into(), 200)));
    assert!(log.contains(&("/1/clouddrive/share/delete".into(), 1)));
    assert!(log.contains(&("/1/clouddrive/file/deep_recycle/recover".into(), 500)));
    assert!(log.contains(&("/1/clouddrive/file/deep_recycle/recover".into(), 1)));
    assert!(log.contains(&("/1/clouddrive/file/delete".into(), 500)));
    assert!(log.contains(&("/1/clouddrive/file/delete".into(), 1)));
}

#[tokio::test]
async fn d04_library_rejects_stale_and_invalid_session_generation_before_network() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = hits.clone();
    let srv = MockHttpServer::spawn(move |_| {
        hits_bg.fetch_add(1, Ordering::SeqCst);
        MockResponse::json(200, json!({"code": 0, "data": {}}))
    });
    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);
    let gen_a = core.session_generation();

    // Switch account -> gen_b
    core.replace_cookies(json!([{"name":"__pus","value":"acct-b","domain":"quark.cn","path":"/"}]))
        .unwrap();
    let gen_b = core.session_generation();
    assert_ne!(gen_a, gen_b);

    // Stale generation on fs.library cloud action & local action must ABORT before hitting server
    assert_eq!(
        core.call(
            "fs.library",
            json!({"action": "star", "fids": ["f1"], "_expectedSessionGeneration": gen_a})
        )
        .await
        .unwrap_err()
        .code,
        "ABORTED"
    );
    assert_eq!(
        core.call(
            "fs.library",
            json!({"action": "pins", "_expectedSessionGeneration": gen_a})
        )
        .await
        .unwrap_err()
        .code,
        "ABORTED"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Invalid generation type -> INVALID_ARG
    assert_eq!(
        core.call(
            "fs.library",
            json!({"action": "star", "fids": ["f1"], "_expectedSessionGeneration": "bad"})
        )
        .await
        .unwrap_err()
        .code,
        "INVALID_ARG"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Current generation succeeds
    let ok = core
        .call(
            "fs.library",
            json!({"action": "star", "fids": ["f1"], "_expectedSessionGeneration": gen_b}),
        )
        .await
        .unwrap();
    assert_eq!(ok["ok"], true);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn d08_d09_d12_pagination_shrunk_size_missing_list_and_dedup_conflict() {
    let srv = MockHttpServer::spawn(move |req| {
        let q = req.target.split_once('?').map(|x| x.1).unwrap_or("");
        let param = |key: &str| -> Option<String> {
            q.split('&').find_map(|pair| {
                let (k, v) = pair.split_once('=')?;
                (k == key).then(|| v.to_owned())
            })
        };
        let page: i64 = param("_page").and_then(|v| v.parse().ok()).unwrap_or(1);
        let pdir = param("pdir_fid").unwrap_or_default();

        if req.target.starts_with("/1/clouddrive/share/sharepage/detail") {
            if pdir == "missing" {
                return MockResponse::json(200, json!({"code": 0, "data": {}, "metadata": {"_total": 5}}));
            }
            if pdir == "non_array" {
                return MockResponse::json(200, json!({"code": 0, "data": {"list": "oops"}, "metadata": {"_total": 5}}));
            }
            if pdir == "real_empty" {
                return MockResponse::json(200, json!({"code": 0, "data": {"list": []}, "metadata": {"_total": 0}}));
            }
            if pdir == "conflict_empty" {
                return MockResponse::json(200, json!({"code": 0, "data": {"list": []}, "metadata": {"_total": 5}}));
            }
            if pdir == "dup_page" {
                return MockResponse::json(
                    200,
                    json!({
                        "code": 0,
                        "data": {"list": [
                            {"fid": "dup1", "file_name": "a.txt", "file_type": 1, "size": 1, "share_fid_token": "t1"},
                            {"fid": "dup1", "file_name": "a.txt", "file_type": 1, "size": 1, "share_fid_token": "t1"}
                        ]},
                        "metadata": {"_total": 1, "_size": 2, "_count": 2}
                    }),
                );
            }
        }

        if pdir == "repeat_loop" {
            return MockResponse::json(
                200,
                json!({
                    "code": 0,
                    "data": {"list": [{"fid": "same", "file_name": "a.txt", "file_type": 1, "size": 1}]},
                    "metadata": {"_total": 5, "_size": 1, "_count": 1}
                }),
            );
        }

        // Shrunk page size (_size=2, _total=5, requested 200) -> 2 + 2 + 1
        let items = match page {
            1 => json!([
                {"fid": "f1", "file_name": "1.txt", "file_type": 1, "size": 1, "share_fid_token": "t1"},
                {"fid": "f2", "file_name": "2.txt", "file_type": 1, "size": 2, "share_fid_token": "t2"}
            ]),
            2 => json!([
                {"fid": "f3", "file_name": "3.txt", "file_type": 1, "size": 3, "share_fid_token": "t3"},
                {"fid": "f4", "file_name": "4.txt", "file_type": 1, "size": 4, "share_fid_token": "t4"}
            ]),
            3 => json!([
                {"fid": "f5", "file_name": "5.txt", "file_type": 1, "size": 5, "share_fid_token": "t5"}
            ]),
            _ => json!([]),
        };
        let cnt = items.as_array().unwrap().len();
        MockResponse::json(
            200,
            json!({
                "code": 0,
                "data": {"list": items},
                "metadata": {"_total": 5, "_size": 2, "_count": cnt}
            }),
        )
    });

    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    // D08: fs.list, fs.search, share.detail all read 2+2+1 = 5 items with size=2
    for (method, base_args, items_key) in [
        ("fs.list", json!({"pdirFid": "0", "size": 200}), "list"),
        ("fs.search", json!({"keyword": "txt", "size": 200}), "list"),
        ("share.detail", json!({"pwdId": "ab12CD34", "stoken": "tok", "pdirFid": "0", "size": 200}), "items"),
    ] {
        let mut fids = Vec::new();
        for page in 1..=3 {
            let mut args = base_args.clone();
            args["page"] = json!(page);
            let res = core.call(method, args).await.unwrap();
            assert_eq!(res["size"], 2, "{method} page {page}");
            assert_eq!(res["hasMore"], page < 3, "{method} page {page}");
            for item in res[items_key].as_array().unwrap() {
                fids.push(item["fid"].as_str().unwrap().to_owned());
            }
        }
        assert_eq!(fids, vec!["f1", "f2", "f3", "f4", "f5"], "{method}");
    }

    // D09: missing or non-array data.list in share.detail returns SERVER error
    for bad_dir in ["missing", "non_array"] {
        let err = core
            .call("share.detail", json!({"pwdId": "ab12CD34", "stoken": "tok", "pdirFid": bad_dir}))
            .await
            .unwrap_err();
        assert_eq!(err.code, "SERVER", "{bad_dir}");
    }
    // Real empty dir -> ok, incomplete: false
    let empty_ok = core
        .call("share.detail", json!({"pwdId": "ab12CD34", "stoken": "tok", "pdirFid": "real_empty"}))
        .await
        .unwrap();
    assert_eq!(empty_ok["items"], json!([]));
    assert_eq!(empty_ok["total"], 0);
    assert_eq!(empty_ok["hasMore"], false);
    assert_eq!(empty_ok["incomplete"], false);

    // Positive total with empty list -> ok, incomplete: true
    let conflict = core
        .call("share.detail", json!({"pwdId": "ab12CD34", "stoken": "tok", "pdirFid": "conflict_empty"}))
        .await
        .unwrap();
    assert_eq!(conflict["items"], json!([]));
    assert_eq!(conflict["total"], 5);
    assert_eq!(conflict["hasMore"], false);
    assert_eq!(conflict["incomplete"], true);

    // D12: duplicate fid within share.detail page deduped; repeated page in fs.listAll stops without duplicating
    let dedup = core
        .call("share.detail", json!({"pwdId": "ab12CD34", "stoken": "tok", "pdirFid": "dup_page"}))
        .await
        .unwrap();
    assert_eq!(dedup["items"].as_array().unwrap().len(), 1);

    let all = core
        .call("fs.listAll", json!({"pdirFid": "repeat_loop", "pageSize": 100}))
        .await
        .unwrap();
    assert_eq!(all["list"].as_array().unwrap().len(), 1);
    assert_eq!(all["truncated"], true);
}

#[tokio::test]
async fn d10_d11_unfinished_without_task_id_and_multi_task_wait_detects_any_failure() {
    let srv = MockHttpServer::spawn(move |req| {
        let path = req.target.split('?').next().unwrap_or("");
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        match path {
            "/1/clouddrive/file/delete" => {
                let first = body["filelist"][0].as_str().unwrap_or("");
                match first {
                    "running_no_id" => MockResponse::json(200, json!({"code": 0, "data": {"status": 1, "finish": false}})),
                    "unsucc_no_id" => MockResponse::json(200, json!({"code": 0, "data": {"success": false, "done": false}})),
                    "multi" => MockResponse::json(200, json!({"code": 0, "data": {"task_ids": ["a", "b", "a"]}})),
                    _ => MockResponse::json(200, json!({"code": 0, "data": {"finish": true}})),
                }
            }
            "/1/clouddrive/task" => {
                if req.target.contains("task_id=a") {
                    MockResponse::json(200, json!({"code": 0, "data": {"task_id": "a", "status": 2}}))
                } else if req.target.contains("task_id=b") {
                    MockResponse::json(200, json!({"code": 0, "data": {"task_id": "b", "status": 3}}))
                } else {
                    MockResponse::json(200, json!({"code": 0, "data": {"task_id": "c", "status": 2}}))
                }
            }
            _ => MockResponse::json(404, json!({"code": 404})),
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    // D10: never done:true without task_id on unfinished/unsuccessful responses
    for fid in ["running_no_id", "unsucc_no_id"] {
        let res = core.call("fs.remove", json!({"fids": [fid]})).await.unwrap();
        assert_eq!(res["done"], false, "{fid} must not report done:true");
        assert_eq!(res["unconfirmed"], true, "{fid}");
    }

    // D11: multi task_ids preserved (deduped), and fs.waitTask fails if ANY task fails (both orders)
    let multi = core.call("fs.remove", json!({"fids": ["multi"]})).await.unwrap();
    assert_eq!(multi["done"], false);
    assert_eq!(multi["taskId"], "a");
    assert_eq!(multi["taskIds"], json!(["a", "b"]));

    let err1 = core
        .call("fs.waitTask", json!({"taskIds": ["a", "b"], "timeout": 2000, "interval": 10}))
        .await
        .unwrap_err();
    assert_eq!(err1.code, "TASK_FAILED");

    let err2 = core
        .call("fs.waitTask", json!({"taskIds": ["b", "a"], "timeout": 2000, "interval": 10}))
        .await
        .unwrap_err();
    assert_eq!(err2.code, "TASK_FAILED");

    let ok = core
        .call("fs.waitTask", json!({"taskIds": ["a", "c"], "timeout": 2000, "interval": 10}))
        .await
        .unwrap();
    assert_eq!(ok["done"], true);
}

#[tokio::test]
async fn g16_g18_g19_deep_recycle_remove_vault_and_devices_error_semantics() {
    use std::sync::atomic::{AtomicU8, Ordering};
    let devices_mode = Arc::new(AtomicU8::new(0)); // 0=need_login, 1=all_500, 2=partial_ok
    let dm_bg = devices_mode.clone();

    let srv = MockHttpServer::spawn(move |req| {
        let path = req.target.split('?').next().unwrap_or("");
        let body: Value = serde_json::from_str(&req.body).unwrap_or(Value::Null);
        match path {
            "/1/clouddrive/file/deep_recycle/recover" => {
                let first = body["record_list"][0].as_str().unwrap_or("");
                match first {
                    "fail3" => MockResponse::json(200, json!({"code": 0, "data": {"status": 3}})),
                    "pending_no_id" => MockResponse::json(200, json!({"code": 0, "data": {"status": 1, "finish": false}})),
                    _ => MockResponse::json(200, json!({"code": 0, "data": {"task_ids": ["dr1", "dr2"]}})),
                }
            }
            "/1/clouddrive/file/sort" => {
                if req.target.contains("pdir_fid=missing") {
                    MockResponse::json(200, json!({"code": 0, "data": {}}))
                } else {
                    MockResponse::json(
                        200,
                        json!({
                            "code": 0,
                            "data": {"list": [{"fid": "s1", "file_name": "sec.txt", "file_type": 1, "size": 0}]},
                            "metadata": {"_size": 1}
                        }),
                    )
                }
            }
            "/1/clouddrive/secret/file/move" => {
                let first = body["filelist"][0].as_str().unwrap_or("");
                if first == "fail3" {
                    MockResponse::json(200, json!({"code": 0, "data": {"failed": true}}))
                } else {
                    MockResponse::json(200, json!({"code": 0, "data": {"task_id": "sm1"}}))
                }
            }
            "/1/clouddrive/device/list" => match dm_bg.load(Ordering::SeqCst) {
                0 => MockResponse::json(401, json!({"code": 31001, "status": 401})),
                1 => MockResponse::json(500, json!({"code": 500, "status": 500})),
                _ => MockResponse::json(200, json!({"code": 0, "data": {"list": [{"name": "Mac", "upload_dm": "mac"}]}})),
            },
            "/1/clouddrive/storage/device"
            | "/1/clouddrive/backup/setting/list"
            | "/1/clouddrive/user/insight" => match dm_bg.load(Ordering::SeqCst) {
                0 => MockResponse::json(200, json!({"code": 0, "data": {}})),
                _ => MockResponse::json(500, json!({"code": 500, "status": 500})),
            },
            _ => MockResponse::json(404, json!({"code": 404})),
        }
    });

    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    // G16: deepRecycleRemove checks accepted_checked and reports movedToRecycle: true
    assert_eq!(
        core.call("fs.library", json!({"action": "deepRecycleRemove", "recordIds": ["fail3"]}))
            .await
            .unwrap_err()
            .code,
        "TASK_FAILED"
    );
    let pending = core
        .call("fs.library", json!({"action": "deepRecycleRemove", "recordIds": ["pending_no_id"]}))
        .await
        .unwrap();
    assert_eq!(pending["done"], false);
    assert_eq!(pending["unconfirmed"], true);
    assert_eq!(pending["movedToRecycle"], true);
    let ok = core
        .call("fs.library", json!({"action": "deepRecycleRemove", "recordIds": ["ok1"]}))
        .await
        .unwrap();
    assert_eq!(ok["ok"], true);
    assert_eq!(ok["movedToRecycle"], true);
    assert_eq!(ok["taskIds"], json!(["dr1", "dr2"]));

    // G18: secret.list validates array & unknown total pagination; secret.move uses accepted_checked
    let gen = core.session_generation();
    core.set_secret_token(gen, "tok".into()).unwrap();
    assert_eq!(
        core.call("secret.list", json!({"pdirFid": "missing"}))
            .await
            .unwrap_err()
            .code,
        "SERVER"
    );
    let sl = core.call("secret.list", json!({"pdirFid": "2", "size": 50})).await.unwrap();
    assert_eq!(sl["total"], -1);
    assert_eq!(sl["size"], 1);
    assert_eq!(sl["hasMore"], true);
    assert_eq!(sl["list"][0]["sizeKnown"], true);
    assert_eq!(
        core.call("secret.move", json!({"fids": ["fail3"], "direction": "in"}))
            .await
            .unwrap_err()
            .code,
        "TASK_FAILED"
    );

    // G19: devices propagates NEED_LOGIN immediately, returns last error when all 4 fail, succeeds on partial
    devices_mode.store(0, Ordering::SeqCst);
    assert_eq!(
        core.call("fs.library", json!({"action": "devices"}))
            .await
            .unwrap_err()
            .code,
        "NEED_LOGIN"
    );
    // Re-auth after NEED_LOGIN marked doc expired
    core.replace_cookies(json!([{"name":"__pus","value":"synthetic2","domain":"quark.cn","path":"/"}]))
        .unwrap();
    devices_mode.store(1, Ordering::SeqCst);
    assert_eq!(
        core.call("fs.library", json!({"action": "devices"}))
            .await
            .unwrap_err()
            .code,
        "SERVER"
    );
    devices_mode.store(2, Ordering::SeqCst);
    let partial = core
        .call("fs.library", json!({"action": "devices"}))
        .await
        .unwrap();
    assert_eq!(partial["devices"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn g17_get_metadata_retries_once_on_transient_5xx_within_timeout() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_bg = attempts.clone();
    let srv = MockHttpServer::spawn(move |_| {
        let n = attempts_bg.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            MockResponse::json(503, json!({"code": 503, "status": 503}))
        } else {
            MockResponse::json(200, json!({"code": 0, "data": {"include_items": 0}}))
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let core = authed_core(dir.path(), &srv.origin);

    // Background fs.dirDetail: first 503 retries once within metadata timeout, second returns empty dir (dir_scan_finish null, include_items 0 -> size: 0, finished: true)
    let res = core
        .call("fs.dirDetail", json!({"fid": "d1", "background": true}))
        .await
        .unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(res["size"], 0);
    assert_eq!(res["finished"], true);
}

#[tokio::test]
async fn l02_g32_a16_settings_persistence_validation_and_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(dir.path()).unwrap();
    let valid_dir = dir.path().join("中文 空格 下载");
    let valid_str = valid_dir.to_string_lossy().to_string();

    core.call(
        "settings.set",
        json!({
            "downloadDir": valid_str,
            "theme": "system",
            "previewSubtitlesEnabled": true,
            "speedCouponEnabled": true,
            "storageBreakdownEnabled": true,
            "folderStatsEnabled": true,
            "fileHistoryEnabled": true,
            "recycleBinEnabled": true
        }),
    )
    .await
    .unwrap();

    // Invalid downloadDir rejected with INVALID_ARG and previous valid downloadDir preserved
    #[cfg(not(windows))]
    {
        for bad in [r"C:\Downloads", "relative/dir", "/tmp/nul\0dir"] {
            assert_eq!(
                core.call("settings.set", json!({"downloadDir": bad}))
                    .await
                    .unwrap_err()
                    .code,
                "INVALID_ARG",
                "bad={bad}"
            );
        }
    }

    drop(core);
    let reopened = Core::open_no_proxy(dir.path()).unwrap();
    let s = reopened.settings();
    assert_eq!(s["downloadDir"], valid_str);
    assert_eq!(s["theme"], "system");
    for key in [
        "previewSubtitlesEnabled",
        "speedCouponEnabled",
        "storageBreakdownEnabled",
        "folderStatsEnabled",
        "fileHistoryEnabled",
        "recycleBinEnabled",
    ] {
        assert_eq!(s[key], true, "{key} must survive restart");
    }
}

#[test]
fn g22_qr_login_commit_clears_secret_token() {
    let dir = tempfile::tempdir().unwrap();
    let core = Core::open_no_proxy(dir.path()).unwrap();
    let gen = core.session_generation();
    core.set_secret_token(gen, "old-secret-tok".into()).unwrap();
    assert!(core.secret_token_in_session(gen).is_some());

    let flow_id = core.reserve_qr_flow();
    core.activate_qr(flow_id, "qr-tok", json!({"cookies": []})).unwrap();
    let verified = crate::qr_login::test_verified_login(&core, flow_id, "qr-tok");
    let res = core.commit_qr_login(verified).unwrap();
    assert_eq!(res["state"], "ok");
    assert!(core.lock_state().secret_token.is_none());
    assert!(core.secret_token_in_session(gen).is_none());
    assert!(core.secret_token_in_session(core.session_generation()).is_none());
}
