use super::*;
use crate::registry::{ToolDef, ToolResult};
use serde_json::json;
use std::future::Future;
use std::pin::Pin;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
#[cfg(unix)] use std::path::Path;

// -----------------------------------------------------------------------
// 测试夹具
// -----------------------------------------------------------------------

struct MockSource {
    enabled: AtomicBool,
    token: String,
    scope: ScopeSnapshot,
}

impl MockSource {
    fn new(token: &str) -> Self {
        Self {
            enabled: AtomicBool::new(true),
            token: token.to_string(),
            scope: ScopeSnapshot {
                remote_roots: vec!["root1".to_string()],
                write_mode: "scoped-write".to_string(),
                allow_delete: false,
                local_read_roots: Vec::new(),
                local_write_roots: vec![std::path::PathBuf::from("/tmp/qk-gw-work")],
            },
        }
    }
}

impl ConfigSource for MockSource {
    fn access(&self) -> AccessSnapshot {
        AccessSnapshot {
            enabled: self.enabled.load(Ordering::SeqCst),
            token: self.token.clone(),
        }
    }
    fn scope(&self) -> ScopeSnapshot {
        self.scope.clone()
    }
    fn generation(&self) -> u64 {
        7
    }
}

#[derive(Default)]
struct MockRegistry {
    gate: tokio::sync::Notify,
    slow_started: tokio::sync::Notify,
}

impl ToolRegistry for MockRegistry {
    fn tools(&self) -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "list_dir",
                description: "列出目录",
                parameters: json!({ "type": "object", "properties": { "pdir_fid": { "type": "string" } } }),
                requires_write: false,
            },
            ToolDef {
                name: "fail_tool",
                description: "总是失败",
                parameters: json!({ "type": "object", "properties": {} }),
                requires_write: false,
            },
            ToolDef {
                name: "slow_tool",
                description: "会挂起的工具",
                parameters: json!({ "type": "object", "properties": {} }),
                requires_write: false,
            },
        ]
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolContext,
        name: &'a str,
        args: &'a Value,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move {
            match name {
                "list_dir" => Ok(json!({
                    "pdir_fid": args.get("pdir_fid").cloned().unwrap_or(json!("root1")),
                    "list": [],
                    "actor": ctx.actor,
                    "generation": ctx.generation,
                    "remote_roots": ctx.scope.remote_roots,
                })),
                "fail_tool" => Err(AgentToolError::new(AgentError::OutOfScope, "不在授权目录内")
                    .with_hint("请在设置中添加该目录")),
                "slow_tool" => {
                    self.slow_started.notify_one();
                    self.gate.notified().await;
                    Ok(json!({ "ok": true }))
                }
                _ => Err(AgentToolError::new(AgentError::InvalidArg, format!("未知工具：{name}"))),
            }
        })
    }
}

struct Harness {
    _tmp: TempDir,
    gateway: StdArc<AgentGateway>,
    endpoint: String,
    source: StdArc<MockSource>,
    registry: StdArc<MockRegistry>,
    journal: StdArc<Journal>,
}

async fn harness_with(auth_timeout_ms: u64) -> Harness {
    harness_with_clock(auth_timeout_ms, None).await
}

async fn harness_with_clock(auth_timeout_ms: u64, now: Option<NowFn>) -> Harness {
    let tmp = TempDir::new().unwrap();
    #[cfg(unix)] let endpoint = tmp.path().join("g.sock").to_string_lossy().to_string();
    #[cfg(windows)] let endpoint=format!(r"\\.\pipe\qk-test-{}",uuid::Uuid::new_v4());
    let source = StdArc::new(MockSource::new("tok-0123456789abcdef"));
    let registry = StdArc::new(MockRegistry::default());
    let journal = StdArc::new(Journal::open(&tmp.path().join("journal")).unwrap());
    let mut gateway = AgentGateway::new(source.clone(), registry.clone(), journal.clone())
        .with_auth_timeout_ms(auth_timeout_ms);
    if let Some(now) = now {
        gateway = gateway.with_now(now);
    }
    let gateway = StdArc::new(gateway);
    gateway.clone().start(&endpoint).await.unwrap();
    Harness { _tmp: tmp, gateway, endpoint, source, registry, journal }
}

struct Conn {
    wr: BridgeWriter,
    rd: BufReader<BridgeReader>,
}

async fn connect(endpoint: &str) -> Conn {
    #[cfg(unix)] let stream:BridgeStream=Box::new(UnixStream::connect(endpoint).await.unwrap());
    #[cfg(windows)] let stream:BridgeStream={
        let deadline=tokio::time::Instant::now()+Duration::from_secs(5);
        loop {match tokio::net::windows::named_pipe::ClientOptions::new().open(endpoint){Ok(stream)=>break Box::new(stream),Err(e)=>{assert!(tokio::time::Instant::now()<deadline,"pipe connect failed: {e}");tokio::time::sleep(Duration::from_millis(10)).await;}}}
    };
    let (rd,wr)=tokio::io::split(stream);
    Conn { wr, rd: BufReader::new(rd) }
}

impl Conn {
    async fn try_send(&mut self, value: &Value) -> bool {
        let mut line = serde_json::to_string(value).unwrap();
        line.push('\n');
        self.wr.write_all(line.as_bytes()).await.is_ok()
    }

    async fn send(&mut self, value: &Value) {
        let mut line = serde_json::to_string(value).unwrap();
        line.push('\n');
        self.wr.write_all(line.as_bytes()).await.unwrap();
    }

    async fn send_raw(&mut self, text: &str) {
        for chunk in text.as_bytes().chunks(32 * 1024) {
            if self.wr.write_all(chunk).await.is_err() {
                break;
            }
        }
    }

    async fn next(&mut self) -> Value {
        self.next_opt().await.expect("连接在收到响应前已关闭")
    }

    async fn next_opt(&mut self) -> Option<Value> {
        loop {
            let mut line = String::new();
            let n = tokio::time::timeout(Duration::from_secs(5), self.rd.read_line(&mut line))
                .await
                .expect("等待响应超时")
                .unwrap();
            if n == 0 {
                return None;
            }
            if line.trim().is_empty() {
                continue;
            }
            return Some(serde_json::from_str(&line).expect("响应必须是 JSON"));
        }
    }

    /// 断言连接在给定时间内被服务端关闭（读到 EOF）。
    async fn expect_closed(&mut self, ms: u64) {
        let mut buf = [0u8; 64];
        let r = tokio::time::timeout(Duration::from_millis(ms), self.rd.read(&mut buf)).await;
        match r {
            Ok(Ok(0)) => {}
            Ok(Ok(_)) => panic!("收到意外数据，连接未被关闭"),
            Ok(Err(_)) => {}
            Err(_) => panic!("连接在 {ms}ms 内未被关闭"),
        }
    }

    async fn authed(&mut self, token: &str) -> Value {
        self.send(&json!({ "id": "auth", "method": "auth", "params": { "token": token, "client": "test" } }))
            .await;
        let res = self.next().await;
        assert_eq!(res["ok"], true, "认证应当成功：{res}");
        res
    }
}

// -----------------------------------------------------------------------
// 1. 请求 id 兜底提取（qck 加固测试 1 的单元断言）
// -----------------------------------------------------------------------

#[test]
fn extract_request_id_anchors_at_object_and_only_takes_scalars() {
    assert_eq!(extract_request_id("{\"id\":\"a\",\"method\":\"ping\"}"), json!("a"));
    // 被截断的 JSON 走字段名兜底
    assert_eq!(extract_request_id("{\"id\":\"a\",\"method\":\"ping\""), json!("a"));
    assert_eq!(extract_request_id("{\"id\":7,\"method\":\"ping\""), json!(7));
    assert_eq!(extract_request_id("{\"id\": -1.5e2}"), json!(-150.0));
    assert_eq!(extract_request_id("{\"id\":true}"), json!(true));
    assert_eq!(extract_request_id("{\"method\":\"ping\""), Value::Null);
    assert_eq!(extract_request_id("{\"id\":null}"), Value::Null);
    assert_eq!(extract_request_id("不是 JSON"), Value::Null);
    assert_eq!(extract_request_id(""), Value::Null);
    assert_eq!(extract_request_id("   "), Value::Null);
    // 嵌套 params.id 不得被当作请求 id（锚定对象开头）
    assert_eq!(
        extract_request_id("{\"method\":\"tools.call\",\"params\":{\"id\":\"nested\",\"text\":\"aaa"),
        Value::Null
    );
    // 字符串未闭合（在扫描上限内被截断）→ null
    assert_eq!(extract_request_id("{\"id\":\"abc"), Value::Null);
    // 转义引号的字符串
    assert_eq!(extract_request_id("{\"id\":\"a\\\"b\",\"method\":\"ping\""), json!("a\"b"));
}

#[test]
fn extract_id_from_buffer_takes_only_the_current_line() {
    assert_eq!(extract_id_from_buffer("{\"id\":\"old\"}\n{\"id\":\"cur\",\"text\":\"aaa"), json!("cur"));
    assert_eq!(extract_id_from_buffer("{\"id\":\"only\"}\n"), json!("only"));
    assert_eq!(extract_id_from_buffer("   \n  "), Value::Null);
    assert_eq!(extract_id_from_buffer(""), Value::Null);
}

#[test]
fn message_limit_exceeds_tool_text_limit() {
    // 规格 §12.3 第 18 条：网关整行上限必须严格大于工具文本参数上限。
    const {
        assert!(
            MAX_MESSAGE_BYTES > crate::tools::MAX_TEXT_BYTES,
            "MAX_MESSAGE_BYTES 必须大于 tools::MAX_TEXT_BYTES"
        )
    };
    const { assert!(MAX_UNAUTHENTICATED_CONNECTIONS < MAX_CONNECTIONS) };
}

// -----------------------------------------------------------------------
// 2. 认证
// -----------------------------------------------------------------------

#[tokio::test]
async fn unauthenticated_connection_only_accepts_auth_ping_hello() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.send(&json!({ "id": "1", "method": "tools.list" })).await;
    let res = c.next().await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["id"], json!("1"));
    assert_eq!(res["error"]["code"], "AGENT_UNAUTHORIZED");
    // ping / hello 未认证也可用
    c.send(&json!({ "id": "2", "method": "ping" })).await;
    assert_eq!(c.next().await["ok"], true);
    c.send(&json!({ "id": "3", "method": "hello" })).await;
    let hello = c.next().await;
    assert_eq!(hello["result"]["authenticated"], false);
    assert_eq!(hello["result"]["requires_auth"], true);
    assert_eq!(hello["result"]["protocol_version"], 1);
    assert_eq!(hello["result"]["server"], "quark-mini");
    h.gateway.stop().await;
}

#[tokio::test]
async fn wrong_token_is_rejected_closed_and_audited_without_leaking() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    let submitted = "deadbeef".repeat(8);
    c.send(&json!({ "id": "1", "method": "auth", "params": { "token": submitted, "client": "evil" } }))
        .await;
    let res = c.next().await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "AGENT_UNAUTHORIZED");
    assert!(!serde_json::to_string(&res).unwrap().contains(&submitted));
    c.expect_closed(2000).await;
    let rows = h.journal.list(20, None);
    assert!(
        rows.iter().any(|r| r["kind"] == "auth" && r["result"] == "rejected"),
        "应记录 auth/rejected"
    );
    h.gateway.stop().await;
}

#[tokio::test]
async fn auth_success_lists_tools_and_returns_protocol_metadata() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    let auth = c.authed(&h.source.token).await;
    assert_eq!(auth["result"]["protocol_version"], 1);
    assert_eq!(auth["result"]["server"], "quark-mini");
    assert_eq!(auth["result"]["tools"], 3);
    c.send(&json!({ "id": "l", "method": "tools.list" })).await;
    let list = c.next().await;
    assert_eq!(list["ok"], true);
    let tools = list["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"list_dir"));
    assert!(names.contains(&"fail_tool"));
    // 字段契约与 qck 一致
    assert_eq!(tools[0]["title"], "");
    assert_eq!(tools[0]["annotations"], json!({}));
    assert!(tools[0]["inputSchema"].is_object());
    // 工具清单不得包含凭据
    assert!(!serde_json::to_string(&list).unwrap().contains(&h.source.token));
    // 审计里有 auth/ok
    let rows = h.journal.list(20, None);
    assert!(rows.iter().any(|r| r["kind"] == "auth" && r["result"] == "ok"));
    h.gateway.stop().await;
}

#[tokio::test]
async fn repeated_auth_on_authenticated_connection_is_idempotent_even_when_pool_is_full() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut conns = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        let mut c = connect(&h.endpoint).await;
        c.authed(&h.source.token).await;
        conns.push(c);
    }
    assert_eq!(h.gateway.status()["connections"], MAX_CONNECTIONS);
    // 池满时，已在池内的连接重复 auth 不得被误杀
    let first = &mut conns[0];
    first
        .send(&json!({ "id": "re", "method": "auth", "params": { "token": h.source.token, "client": "c0" } }))
        .await;
    let res = first.next().await;
    assert_eq!(res["ok"], true, "重复 auth 不应被连接上限拒绝：{res}");
    first.send(&json!({ "id": "p", "method": "ping" })).await;
    assert_eq!(first.next().await["ok"], true);
    drop(conns);
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 3. 认证超时
// -----------------------------------------------------------------------

#[tokio::test]
async fn auth_timeout_closes_connection_and_is_audited() {
    // 缩短超时（常量语义不变，只是测试不等待 5 秒）。
    let h = harness_with(200).await;
    let mut c = connect(&h.endpoint).await;
    c.send(&json!({ "id": "ping", "method": "ping" })).await;
    assert_eq!(c.next().await["ok"], true);
    c.expect_closed(2000).await;
    let rows = h.journal.list(20, None);
    assert!(
        rows.iter().any(|r| r["kind"] == "auth" && r["result"] == "timeout"),
        "认证超时应被审计"
    );
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 4. 消息上限与 id 关联
// -----------------------------------------------------------------------

#[tokio::test]
async fn oversized_message_returns_limit_with_request_id() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    // id 放在最前面；正文顶到超过上限，使整行既超限、又在被截断后无法整体解析
    let pad = "a".repeat(MAX_MESSAGE_BYTES + 4096);
    let line = format!("{{\"id\":\"big-req-1\",\"method\":\"tools.call\",\"params\":{{\"name\":\"list_dir\",\"arguments\":{{\"pad\":\"{pad}\"}}}}}}\n");
    c.send_raw(&line).await;
    let res = c.next().await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "AGENT_LIMIT");
    assert_eq!(res["id"], json!("big-req-1"));
    h.gateway.stop().await;
}

#[tokio::test]
async fn oversized_message_without_id_returns_null_id() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    let pad = "b".repeat(MAX_MESSAGE_BYTES + 4096);
    let line = format!("{{\"method\":\"tools.call\",\"params\":{{\"name\":\"list_dir\",\"arguments\":{{\"pad\":\"{pad}\"}}}}}}\n");
    c.send_raw(&line).await;
    let res = c.next().await;
    assert_eq!(res["error"]["code"], "AGENT_LIMIT");
    assert_eq!(res["id"], Value::Null);
    h.gateway.stop().await;
}

#[tokio::test]
async fn queue_overflow_returns_the_dropped_line_id() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    // 一次性灌入 MAX_QUEUED_REQUESTS + 1 条慢请求：第 (MAX_QUEUED_REQUESTS+1) 条在入队时判定超限。
    let mut payload = String::new();
    for i in 0..=MAX_QUEUED_REQUESTS {
        payload.push_str(&format!(
            "{}\n",
            json!({ "id": format!("q{i}"), "method": "tools.call", "params": { "name": "slow_tool", "arguments": {} } })
        ));
    }
    c.send_raw(&payload).await;
    // 第一条被 worker 取走后开始执行（挂起），其余排队直到超限。
    let mut found = None;
    for _ in 0..=MAX_QUEUED_REQUESTS {
        let msg = c.next().await;
        if msg["error"]["code"] == "AGENT_LIMIT" {
            found = Some(msg);
            break;
        }
    }
    let res = found.expect("应收到排队超限响应");
    assert_eq!(res["id"], json!(format!("q{MAX_QUEUED_REQUESTS}")));
    // 放行挂起的工具，避免测试结束时有任务悬挂
    h.registry.gate.notify_one();
    h.gateway.stop().await;
}

#[tokio::test]
async fn invalid_json_returns_id_and_connection_survives() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    c.send_raw("{\"id\":\"bad-1\",\"method\":\"ping\"\n").await;
    let bad = c.next().await;
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "AGENT_INVALID_ARG");
    assert!(bad["error"]["message"].as_str().unwrap().contains("不是合法 JSON"));
    assert_eq!(bad["id"], json!("bad-1"));
    // 非法 JSON 不关闭连接
    c.send(&json!({ "id": "ok", "method": "ping" })).await;
    assert_eq!(c.next().await["ok"], true);
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 5. 单连接限速
// -----------------------------------------------------------------------

#[tokio::test]
async fn rate_limit_triggers_at_boundary_with_request_id() {
    // 冻结时钟：窗口（1 秒）不会中途重置，第 51 条必定触发（qck 加固测试同法）。
    let h = harness_with_clock(AUTH_TIMEOUT_MS, Some(StdArc::new(|| 1))).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    let mut limit = None;
    let mut seq = 0;
    // 分批发送并读回，避免排队上限先被触发。
    'outer: for _batch in 0..6 {
        let mut ids = Vec::new();
        for _ in 0..20 {
            seq += 1;
            ids.push(format!("r{seq}"));
        }
        for id in &ids {
            if !c.try_send(&json!({ "id": id, "method": "ping" })).await {
                break;
            }
        }
        for id in &ids {
            let Some(res) = c.next_opt().await else {
                break;
            };
            if res["error"]["code"] == "AGENT_LIMIT" {
                limit = Some((id.clone(), res));
                break 'outer;
            }
        }
    }
    let (id, res) = limit.expect("连续请求应触发单连接限速");
    assert_eq!(res["id"], json!(id), "限速错误必须带上该请求的 id");
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 6. 连接池
// -----------------------------------------------------------------------

#[tokio::test]
async fn unauthenticated_pool_limit_rejects_new_connections_immediately() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    // 合法适配器先认证：随后即使未认证池被灌满，它也必须继续可用
    let mut legit = connect(&h.endpoint).await;
    legit.authed(&h.source.token).await;
    let mut idle = Vec::new();
    for _ in 0..MAX_UNAUTHENTICATED_CONNECTIONS {
        idle.push(connect(&h.endpoint).await);
    }
    // 再来一条就超限：必须立即断开（远早于认证超时）
    let mut extra = connect(&h.endpoint).await;
    extra.expect_closed(200).await;
    // 已认证连接不受影响
    legit.send(&json!({ "id": "p", "method": "ping" })).await;
    assert_eq!(legit.next().await["ok"], true);
    // 释放未认证池后可以重新认证（不是永久锁死）
    drop(idle);
    tokio::time::sleep(Duration::from_millis(100)).await;
    let mut fresh = connect(&h.endpoint).await;
    fresh.authed(&h.source.token).await;
    drop((fresh, legit));
    h.gateway.stop().await;
}

#[tokio::test]
async fn authenticated_pool_limit_rejects_new_connection() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut conns = Vec::new();
    for _ in 0..MAX_CONNECTIONS {
        let mut c = connect(&h.endpoint).await;
        c.authed(&h.source.token).await;
        conns.push(c);
    }
    let mut extra = connect(&h.endpoint).await;
    extra.expect_closed(500).await;
    drop(conns);
    h.gateway.stop().await;
}

#[tokio::test]
async fn status_reports_connections_tools_and_calls() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    c.send(&json!({ "id": "call", "method": "tools.call", "params": { "name": "list_dir", "arguments": {} } }))
        .await;
    let call = c.next().await;
    assert_eq!(call["ok"], true);
    // 工具上下文：actor 来自认证的 client label（test），generation/scope 实时取自 ConfigSource
    assert_eq!(call["result"]["actor"], "test");
    assert_eq!(call["result"]["generation"], 7);
    assert_eq!(call["result"]["remote_roots"], json!(["root1"]));
    c.send(&json!({ "id": "st", "method": "status" })).await;
    let st = c.next().await;
    let result = &st["result"];
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["connections"], 1);
    assert_eq!(result["callsServed"], 1);
    assert_eq!(result["toolCount"], 3);
    assert_eq!(result["running"], true);
    assert_eq!(result["endpoint"], h.endpoint);
    drop(c);
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 7. tools.call 错误形状与审计
// -----------------------------------------------------------------------

#[tokio::test]
async fn tool_error_carries_code_hint_and_is_audited() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    // 先来一条成功调用（审计必须同时覆盖 ok 与 error）
    c.send(&json!({ "id": "ok", "method": "tools.call", "params": { "name": "list_dir", "arguments": {} } }))
        .await;
    assert_eq!(c.next().await["ok"], true);
    c.send(&json!({ "id": "f", "method": "tools.call", "params": { "name": "fail_tool", "arguments": {} } }))
        .await;
    let res = c.next().await;
    assert_eq!(res["ok"], false);
    assert_eq!(res["error"]["code"], "AGENT_OUT_OF_SCOPE");
    assert_eq!(res["error"]["hint"], "请在设置中添加该目录");
    // 未知工具 → INVALID_ARG
    c.send(&json!({ "id": "u", "method": "tools.call", "params": { "name": "nope", "arguments": {} } }))
        .await;
    let unknown = c.next().await;
    assert_eq!(unknown["error"]["code"], "AGENT_INVALID_ARG");
    assert!(unknown["error"]["message"].as_str().unwrap().contains("未知工具"));
    // 审计：ok / error 都有，且不落盘凭据
    let rows = h.journal.list(50, None);
    assert!(rows.iter().any(|r| r["kind"] == "tool_call" && r["result"] == "error"));
    assert!(rows.iter().any(|r| r["kind"] == "tool_call" && r["result"] == "ok"));
    assert!(!serde_json::to_string(&rows).unwrap().contains(&h.source.token));
    h.gateway.stop().await;
}

#[tokio::test]
async fn disabled_source_blocks_start_and_calls() {
    let tmp = TempDir::new().unwrap();
    #[cfg(unix)] let endpoint = tmp.path().join("g.sock").to_string_lossy().to_string();
    #[cfg(windows)] let endpoint=format!(r"\\.\pipe\qk-test-{}",uuid::Uuid::new_v4());
    let source = StdArc::new(MockSource::new("tok-x"));
    source.enabled.store(false, Ordering::SeqCst);
    let registry = StdArc::new(MockRegistry::default());
    let journal = StdArc::new(Journal::open(&tmp.path().join("journal")).unwrap());
    let gateway = StdArc::new(AgentGateway::new(source.clone(), registry, journal));
    let err = gateway.clone().start(&endpoint).await.unwrap_err();
    assert_eq!(err.code, AgentError::Disabled);
    assert_eq!(gateway.status()["running"], false);

    // 已认证后再停用：凭据正确也拒绝工具调用
    source.enabled.store(true, Ordering::SeqCst);
    gateway.clone().start(&endpoint).await.unwrap();
    let mut c = connect(&endpoint).await;
    c.authed("tok-x").await;
    source.enabled.store(false, Ordering::SeqCst);
    c.send(&json!({ "id": "x", "method": "tools.call", "params": { "name": "list_dir", "arguments": {} } }))
        .await;
    let res = c.next().await;
    assert_eq!(res["error"]["code"], "AGENT_DISABLED");
    assert_eq!(gateway.status()["authFailures"], 0);
    drop(c);
    gateway.stop().await;
}

// -----------------------------------------------------------------------
// 8. handle_message 输入校验（qck 加固测试 3）
// -----------------------------------------------------------------------

#[tokio::test]
async fn handle_message_rejects_non_object_and_non_string_method() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let control = h.gateway.test_control();
    let mut session = Session::default();
    // 非对象/数组 → "请求必须是 JSON 对象"，id=null
    for bad in [json!(123), json!("x"), json!([1, 2]), Value::Null] {
        let r = h.gateway.handle_message(&control, &mut session, &bad).await;
        assert_eq!(r.payload["ok"], false);
        assert_eq!(r.payload["error"]["code"], "AGENT_INVALID_ARG");
        assert_eq!(r.payload["error"]["message"], "请求必须是 JSON 对象");
        assert_eq!(r.payload["id"], Value::Null);
    }
    // 非字符串 method → 明确拒绝（早期 String() 强转会让 ["ping"] 通过）
    for bad in [json!(["ping"]), json!({}), json!(42), json!(true)] {
        let r = h
            .gateway
            .handle_message(&control, &mut session, &json!({ "id": "u1", "method": bad }))
            .await;
        assert_eq!(r.payload["error"]["code"], "AGENT_INVALID_ARG");
        assert_eq!(r.payload["error"]["message"], "method 必须是字符串");
        assert_eq!(r.payload["id"], json!("u1"));
    }
    // 缺失 method
    let r = h.gateway.handle_message(&control, &mut session, &json!({ "id": "u2" })).await;
    assert_eq!(r.payload["error"]["message"], "缺少 method 字段");
    // ping 放行
    let r = h
        .gateway
        .handle_message(&control, &mut session, &json!({ "id": "u3", "method": "ping" }))
        .await;
    assert_eq!(r.payload["ok"], true);
    // 未认证的 tools.call → UNAUTHORIZED
    let r = h
        .gateway
        .handle_message(&control, &mut session, &json!({ "id": "u4", "method": "tools.call" }))
        .await;
    assert_eq!(r.payload["error"]["code"], "AGENT_UNAUTHORIZED");
    // 认证成功：close 标志不进入响应体
    let r = h
        .gateway
        .handle_message(
            &control,
            &mut session,
            &json!({ "id": "a", "method": "auth", "params": { "token": h.source.token } }),
        )
        .await;
    assert_eq!(r.payload["ok"], true);
    assert!(!r.payload.as_object().unwrap().contains_key("close"));
    assert!(!r.close);
    h.gateway.stop().await;
}

// -----------------------------------------------------------------------
// 9. start/stop 生命周期
// -----------------------------------------------------------------------

#[tokio::test]
async fn start_is_idempotent_stop_removes_socket_and_is_safe_to_repeat() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    #[cfg(unix)] assert!(Path::new(&h.endpoint).exists());
    // 幂等：再次 start 不报错也不换端点
    h.gateway.clone().start(&h.endpoint).await.unwrap();
    // 断连后 stop 删除 socket 文件
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;
    h.gateway.stop().await;
    #[cfg(unix)]
    assert!(!Path::new(&h.endpoint).exists(), "stop 后 socket 文件应被删除");
    assert_eq!(h.gateway.status()["running"], false);
    // 重复 stop 安全
    h.gateway.stop().await;
    // 审计里有 started/stopped
    let rows = h.journal.list(50, None);
    assert!(rows.iter().any(|r| r["kind"] == "gateway" && r["result"] == "started"));
    assert!(rows.iter().any(|r| r["kind"] == "gateway" && r["result"] == "stopped"));
    drop(c);
}

#[cfg(unix)]
#[tokio::test]
async fn stale_socket_file_is_replaced_but_regular_file_is_refused() {
    let tmp = TempDir::new().unwrap();
    let source = StdArc::new(MockSource::new("tok-y"));
    let registry = StdArc::new(MockRegistry::default());
    let journal = StdArc::new(Journal::open(&tmp.path().join("journal")).unwrap());
    let gateway = StdArc::new(AgentGateway::new(source.clone(), registry, journal));
    // 普通文件占位 → 明确拒绝，且不得误删用户文件
    let occupied = tmp.path().join("occupied.sock");
    std::fs::write(&occupied, b"user data").unwrap();
    let err = gateway.clone().start(&occupied.to_string_lossy()).await.unwrap_err();
    assert_eq!(err.code, AgentError::Internal);
    assert!(err.message.contains("不是 socket 文件"));
    assert_eq!(std::fs::read(&occupied).unwrap(), b"user data");
    // 残留 socket（上一次进程遗留）→ 清理并成功监听
    let stale = tmp.path().join("stale.sock");
    {
        let _ = std::os::unix::net::UnixListener::bind(&stale).unwrap();
    }
    assert!(stale.exists());
    gateway.clone().start(&stale.to_string_lossy()).await.unwrap();
    assert_eq!(gateway.status()["running"], true);
    gateway.stop().await;
}

// -----------------------------------------------------------------------
// 10. 工具上下文与审计参数摘要
// -----------------------------------------------------------------------

#[test]
fn summarize_args_keeps_whitelist_and_text_bytes_only() {
    let args = json!({
        "fid": "f1",
        "pdir_fid": "p1",
        "text": "你好",
        "cookie": "SID=1",
        "nested": { "x": 1 },
        "limit": 10,
    });
    let out = summarize_args(&args);
    assert_eq!(out["fid"], "f1");
    assert_eq!(out["pdir_fid"], "p1");
    assert_eq!(out["limit"], 10);
    assert_eq!(out["text_bytes"], 6);
    assert!(out.get("text").is_none(), "正文内容不得落盘");
    assert!(out.get("cookie").is_none(), "非白名单键不得落盘");
    assert!(out.get("nested").is_none());
}

#[test]
fn client_label_trims_sanitizes_and_falls_back_to_unknown() {
    assert_eq!(client_label(None), "unknown");
    assert_eq!(client_label(Some(&json!({}))), "unknown");
    assert_eq!(
        client_label(Some(&json!({ "client": "mcp client", "client_version": "1.0" }))),
        "mcpclient/1.0"
    );
    assert_eq!(client_label(Some(&json!({ "client": "只读客户端" }))), "");
    let long = "a".repeat(100);
    assert_eq!(
        client_label(Some(&json!({ "client": long }))).chars().count(),
        64
    );
}

#[tokio::test]
async fn out_of_band_cancel_aborts_inflight_and_queued_tool_calls() {
    let h = harness_with(AUTH_TIMEOUT_MS).await;
    let mut c = connect(&h.endpoint).await;
    c.authed(&h.source.token).await;

    c.send(&json!({
        "id": "slow-1",
        "method": "tools.call",
        "params": { "name": "slow_tool", "arguments": {} }
    }))
    .await;
    tokio::time::timeout(Duration::from_secs(2), h.registry.slow_started.notified())
        .await
        .expect("slow_tool 应已开始执行");

    // 再排队一条待执行调用与一条针对 queued 请求的取消、再取消正在执行中的请求
    c.send(&json!({
        "id": "queued-2",
        "method": "tools.call",
        "params": { "name": "list_dir", "arguments": {} }
    }))
    .await;
    c.send(&json!({
        "id": "cancel-q",
        "method": "cancel",
        "params": { "id": "queued-2" }
    }))
    .await;
    c.send(&json!({
        "id": "cancel-1",
        "method": "cancel",
        "params": { "id": "slow-1" }
    }))
    .await;

    let mut replies = Vec::new();
    for _ in 0..4 {
        let r = tokio::time::timeout(Duration::from_secs(2), c.next())
            .await
            .expect("带外取消后应立即收到全部响应");
        replies.push(r);
    }
    let r_slow = replies.iter().find(|r| r["id"] == "slow-1").unwrap();
    assert_eq!(r_slow["ok"], false);
    assert_eq!(r_slow["error"]["code"], "ABORTED");

    let r_queued = replies.iter().find(|r| r["id"] == "queued-2").unwrap();
    assert_eq!(r_queued["ok"], false);
    assert_eq!(r_queued["error"]["code"], "ABORTED");

    let r_cancel1 = replies.iter().find(|r| r["id"] == "cancel-1").unwrap();
    assert_eq!(r_cancel1["ok"], true);
    assert_eq!(r_cancel1["result"]["cancelled"], true);

    drop(c);
    h.gateway.stop().await;
}
