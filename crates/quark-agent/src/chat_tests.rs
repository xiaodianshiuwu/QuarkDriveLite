use super::*;
use crate::chat_config::ChatConfigManager;
use crate::config::ScopeSnapshot;
use crate::registry::{ToolDef, ToolResult};
use serde_json::json;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::future::Future;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::pin::Pin;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

// -----------------------------------------------------------------------
// 假 OpenAI 兼容端点（本地 std TcpListener，绝不访问外网）
// -----------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Recorded {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
}

enum Scripted {
    Json(Value),
    Http { status: u16, body: String },
    Raw(String),
}

struct FakeLlm {
    base_url: String,
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Recorded>>>,
    script: Arc<Mutex<VecDeque<Scripted>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

fn read_http_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut data: Vec<u8> = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => return None,
            Ok(n) => {
                data.extend_from_slice(&buf[..n]);
                if data.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(_) => return None,
        }
        if data.len() > 1 << 20 {
            return None;
        }
    }
    let header_end = data.windows(4).position(|w| w == b"\r\n\r\n")? + 4;
    let head = String::from_utf8_lossy(&data[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split_whitespace();
    let method = request_line.next()?.to_string();
    let path = request_line.next()?.to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    while data.len() < header_end + content_length {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => data.extend_from_slice(&buf[..n]),
            Err(_) => break,
        }
    }
    let body_bytes = &data[header_end..(header_end + content_length).min(data.len())];
    let body = if body_bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(body_bytes).unwrap_or(Value::Null)
    };
    Some(Recorded { method, path, headers, body })
}

fn write_http_response(stream: &mut TcpStream, status: u16, body: &str) {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        403 => "Forbidden",
        500 => "Internal Server Error",
        _ => "Status",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
    let _ = stream.flush();
}

impl FakeLlm {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("绑定本地端口");
        listener.set_nonblocking(true).expect("nonblocking");
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let script = Arc::new(Mutex::new(VecDeque::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let requests = requests.clone();
            let script = script.clone();
            let stop = stop.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            let _ = stream.set_nonblocking(false);
                            if let Some(recorded) = read_http_request(&mut stream) {
                                requests.lock().unwrap().push(recorded);
                            }
                            let scripted = script
                                .lock()
                                .unwrap()
                                .pop_front()
                                .unwrap_or(Scripted::Http {
                                    status: 500,
                                    body: "{\"error\":\"no scripted response\"}".to_string(),
                                });
                            match scripted {
                                Scripted::Json(v) => {
                                    write_http_response(&mut stream, 200, &v.to_string())
                                }
                                Scripted::Http { status, body } => {
                                    write_http_response(&mut stream, status, &body)
                                }
                                Scripted::Raw(raw) => write_http_response(&mut stream, 200, &raw),
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Self {
            base_url: format!("http://127.0.0.1:{}/v1", addr.port()),
            addr,
            requests,
            script,
            stop,
            thread: Some(thread),
        }
    }

    fn push(&self, response: Scripted) {
        self.script.lock().unwrap().push_back(response);
    }

    fn requests(&self) -> Vec<Recorded> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for FakeLlm {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // 唤醒阻塞在 accept 的线程（nonblocking + sleep 轮询，这里只是尽快退出）。
        let _ = TcpStream::connect(self.addr);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// -----------------------------------------------------------------------
// 假工具注册表与配置源
// -----------------------------------------------------------------------

#[derive(Clone)]
struct MockSource {
    scope: ScopeSnapshot,
}

impl ConfigSource for MockSource {
    fn access(&self) -> crate::gateway::AccessSnapshot {
        crate::gateway::AccessSnapshot { enabled: true, token: "tok".into() }
    }
    fn scope(&self) -> ScopeSnapshot {
        self.scope.clone()
    }
    fn generation(&self) -> u64 {
        3
    }
}

struct ChatRegistry {
    directive: Mutex<Value>,
}

impl ToolRegistry for ChatRegistry {
    fn tools(&self) -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "list_dir",
                description: "列出目录内容",
                parameters: json!({
                    "type": "object",
                    "properties": { "pdir_fid": { "type": "string" } },
                }),
                requires_write: false,
            },
            ToolDef {
                name: "fail_tool",
                description: "总是失败的工具",
                parameters: json!({ "type": "object", "properties": {} }),
                requires_write: false,
            },
        ]
    }

    fn call_tool<'a>(
        &'a self,
        ctx: &'a ToolContext,
        name: &'a str,
        _args: &'a Value,
    ) -> Pin<Box<dyn Future<Output = ToolResult> + Send + 'a>> {
        Box::pin(async move {
            match name {
                "list_dir" => {
                    let mut v = self.directive.lock().unwrap().clone();
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("actor".into(), json!(ctx.actor));
                        obj.insert("generation".into(), json!(ctx.generation));
                    }
                    Ok(v)
                }
                "fail_tool" => Err(AgentToolError::new(
                    AgentError::ReadOnly,
                    "目录只读，不能写入",
                )
                .with_hint("请在客户端把该目录改为「可读写」")),
                _ => Err(AgentToolError::new(
                    AgentError::InvalidArg,
                    format!("未知工具：{name}"),
                )),
            }
        })
    }
}

struct ChatFixture {
    _tmp: TempDir,
    chat: AgentChat,
    llm: FakeLlm,
    config: Arc<ChatConfigManager>,
    journal: Arc<Journal>,
    events: Arc<Mutex<Vec<Value>>>,
}

fn event_cb(events: &Arc<Mutex<Vec<Value>>>) -> EventCallback {
    let events = events.clone();
    Arc::new(move |v: Value| events.lock().unwrap().push(v))
}

fn new_fixture(tag: &str) -> ChatFixture {
    let tmp = TempDir::new().unwrap();
    let profile = tmp.path().join(tag);
    std::fs::create_dir_all(&profile).unwrap();
    let config = Arc::new(ChatConfigManager::open(&profile).unwrap());
    let journal = Arc::new(Journal::open(&tmp.path().join("journal")).unwrap());
    let source = Arc::new(MockSource {
        scope: ScopeSnapshot {
            remote_roots: vec!["root1".into()],
            write_mode: "read-only".into(),
            allow_delete: false,
            local_read_roots: vec![],
            local_write_roots: vec![],
        },
    });
    let registry = Arc::new(ChatRegistry {
        directive: Mutex::new(json!({ "list": [{ "name": "a.txt" }], "hasMore": false })),
    });
    let llm = FakeLlm::start();
    let chat = AgentChat::new(source, registry, config.clone(), Some(journal.clone()));
    let events = Arc::new(Mutex::new(Vec::new()));
    ChatFixture { _tmp: tmp, chat, llm, config, journal, events }
}

impl ChatFixture {
    fn configure(&self, max_rounds: u32) {
        self.config
            .update(&json!({
                "baseUrl": self.llm.base_url,
                "model": "fake-model",
                "apiKey": "sk-fake-for-test",
                "maxRounds": max_rounds,
            }))
            .unwrap();
    }

    fn types(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .map(|e| e["type"].as_str().unwrap_or("").to_string())
            .collect()
    }

    fn events_of(&self, kind: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == kind)
            .cloned()
            .collect()
    }
}

fn tool_calls_round(calls: Value) -> Scripted {
    Scripted::Json(json!({
        "choices": [{ "message": { "role": "assistant", "content": "", "tool_calls": calls } }],
    }))
}

fn final_round(content: &str) -> Scripted {
    Scripted::Json(json!({
        "choices": [{ "message": { "role": "assistant", "content": content } }],
    }))
}

fn one_call(id: &str, name: &str, args: &str) -> Value {
    json!({ "id": id, "type": "function", "function": { "name": name, "arguments": args } })
}

// -----------------------------------------------------------------------
// 1. 正常两轮：请求格式 + 工具执行 + 事件序列
// -----------------------------------------------------------------------

#[tokio::test]
async fn tool_calls_without_name_are_dropped_everywhere() {
    // 复核 P1：无 function.name 的调用不回填/不执行/不补 tool 响应——
    // 否则产生孤儿 tool 消息，严格 OpenAI 兼容服务下一轮 400 无法自愈。
    let f = new_fixture("no-name-drop");
    f.configure(4);
    f.llm.push(tool_calls_round(json!([
        one_call("c1", "list_dir", "{\"pdir_fid\":\"root1\"}"),
        {"id": "c2", "type": "function", "function": {"name": "", "arguments": "{}"}},
        {"id": "c3", "type": "function", "function": {"arguments": "{}"}},
    ])));
    f.llm.push(final_round("完成"));
    let out = f.chat.send("触发畸形调用", None).await.unwrap();
    // 只执行了 1 个有效调用
    assert_eq!(out.tool_calls.len(), 1, "无 name 调用应被丢弃: {}", serde_json::to_string(&out.tool_calls).unwrap());
    // history 中不应有指向已丢弃 id 的孤儿 tool 消息，assistant.tool_calls 不含空 name
    let st = f.chat.state.lock().unwrap();
    for m in &st.messages {
        if m["role"] == json!("tool") {
            let id = m.get("tool_call_id").and_then(|v| v.as_str()).unwrap_or("");
            assert_ne!(id, "c2", "孤儿 tool 消息（c2 无 name 却补了响应）");
            assert_ne!(id, "c3", "孤儿 tool 消息（c3 无 name 却补了响应）");
        }
        if m["role"] == json!("assistant") {
            if let Some(tc) = m.get("tool_calls").and_then(|v| v.as_array()) {
                for c in tc {
                    let n = c["function"]["name"].as_str().unwrap_or("");
                    assert!(!n.trim().is_empty(), "assistant.tool_calls 不应含空 name: {c}");
                }
            }
        }
    }
}

#[tokio::test]
async fn two_round_flow_asserts_openai_request_shape_and_events() {
    let f = new_fixture("two-round");
    f.configure(4);
    f.llm.push(tool_calls_round(json!([
        one_call("call_1", "list_dir", "{\"pdir_fid\":\"root1\"}"),
    ])));
    f.llm.push(final_round("完成：根目录有 a.txt"));
    let events = event_cb(&f.events);
    let outcome = f
        .chat
        .send("列出根目录", Some(events))
        .await
        .expect("send 应成功");
    assert_eq!(outcome.reply, "完成：根目录有 a.txt");
    assert_eq!(outcome.rounds, 2);
    assert_eq!(outcome.stopped, None);
    assert_eq!(outcome.tool_calls.len(), 1);
    assert_eq!(outcome.tool_calls[0]["name"], "list_dir");
    assert_eq!(outcome.tool_calls[0]["ok"], true);
    assert_eq!(outcome.tool_calls[0]["title"], "");

    let reqs = f.llm.requests();
    assert_eq!(reqs.len(), 2);
    // 请求头：Bearer Key + JSON
    assert_eq!(reqs[0].headers["authorization"], "Bearer sk-fake-for-test");
    assert_eq!(reqs[0].headers["content-type"], "application/json");
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/v1/chat/completions");
    // 请求体：非流式 + tool_choice auto + 全量工具
    let body = &reqs[0].body;
    assert_eq!(body["model"], "fake-model");
    assert_eq!(body["stream"], false);
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["temperature"], 0.3);
    let tools = body["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["type"], "function");
    assert_eq!(tools[0]["function"]["name"], "list_dir");
    assert_eq!(tools[0]["function"]["description"], "列出目录内容");
    assert!(tools[0]["function"]["parameters"].is_object());
    // system 消息带授权提示；用户消息原文
    let msgs = body["messages"].as_array().unwrap();
    assert_eq!(msgs[0]["role"], "system");
    assert!(msgs[0]["content"]
        .as_str()
        .unwrap()
        .contains("授权范围由客户端在每次工具调用时强制校验"));
    assert_eq!(msgs[1]["role"], "user");
    assert_eq!(msgs[1]["content"], "列出根目录");
    // 第二轮：工具响应与 tool_calls 配对；工具上下文 actor=chat / generation 实时
    let msgs2 = reqs[1].body["messages"].as_array().unwrap();
    let last = msgs2.last().unwrap();
    assert_eq!(last["role"], "tool");
    assert_eq!(last["tool_call_id"], "call_1");
    assert_eq!(last["name"], "list_dir");
    assert!(last["content"].as_str().unwrap().contains("\"actor\":\"chat\""));
    assert!(last["content"].as_str().unwrap().contains("\"generation\":3"));
    // 事件序列：round → tool_start → tool_end → round → done
    assert_eq!(
        f.types(),
        vec!["round", "tool_start", "tool_end", "round", "done"]
    );
    let rounds = f.events_of("round");
    assert_eq!(rounds[0]["round"], 1);
    assert_eq!(rounds[0]["maxRounds"], 4);
    assert_eq!(rounds[1]["round"], 2);
    let starts = f.events_of("tool_start");
    assert_eq!(starts[0]["callId"], "call_1");
    assert_eq!(starts[0]["args"], "{\"pdir_fid\":\"root1\"}");
    let ends = f.events_of("tool_end");
    assert_eq!(ends[0]["ok"], true);
    assert!(ends[0]["ms"].is_number());
    assert!(ends[0]["summary"].as_str().unwrap().contains("a.txt"));
    let done = f.events_of("done");
    assert_eq!(done[0]["reply"], "完成：根目录有 a.txt");
    assert_eq!(done[0]["rounds"], 2);
    // transcript 结构：user + assistant（含 rounds/ms）
    let history = f.chat.history(None);
    assert_eq!(history.len(), 2);
    assert_eq!(history[0]["role"], "user");
    assert_eq!(history[0]["text"], "列出根目录");
    assert_eq!(history[1]["role"], "assistant");
    assert_eq!(history[1]["rounds"], 2);
    // 审计 actor=chat，且不含 API Key
    let rows = f.journal.list(50, None);
    assert!(rows
        .iter()
        .any(|r| r["kind"] == "tool_call" && r["actor"] == "chat" && r["tool"] == "list_dir"));
    assert!(!serde_json::to_string(&rows).unwrap().contains("sk-fake-for-test"));
    // 历史/状态绝不泄漏 Key
    let status_text = serde_json::to_string(&f.chat.status()).unwrap();
    assert!(!status_text.contains("sk-fake-for-test"));
    assert!(!status_text.contains("\"apiKey\""));
}

// -----------------------------------------------------------------------
// 2. 工具结果：先脱敏再截断
// -----------------------------------------------------------------------

#[tokio::test]
async fn tool_result_is_redacted_before_truncation() {
    let f = new_fixture("redact-truncate");
    f.configure(4);
    let long_text = "a".repeat(30_000);
    {
        // 直接替换工具返回：含敏感键、签名直链与超长正文
        // 注意 serde_json 默认按字母序序列化对象键：cookie < note < text < url，
        // 因此截断发生在 url 之前是预期行为（正常数据里 URL 也总是被正文挤到后面）；
        // "脱敏标记可见"只在不截断的短结果上断言。
        let registry = Arc::new(ChatRegistry {
            directive: Mutex::new(json!({
                "cookie": "SID=super-secret",
                "url": "https://cdn.example.com/f/1?sign=abc&st=9",
                "note": "保留",
                "text": long_text,
            })),
        });
        let chat = AgentChat::new(
            Arc::new(MockSource {
                scope: ScopeSnapshot {
                    remote_roots: vec!["root1".into()],
                    write_mode: "read-only".into(),
                    allow_delete: false,
                    local_read_roots: vec![],
                    local_write_roots: vec![],
                },
            }),
            registry,
            f.config.clone(),
            Some(f.journal.clone()),
        );
        f.llm.push(tool_calls_round(json!([
            one_call("c1", "list_dir", "{}"),
        ])));
        f.llm.push(final_round("好"));
        let outcome = chat.send("看看", None).await.unwrap();
        assert_eq!(outcome.reply, "好");
    }
    let reqs = f.llm.requests();
    let tool_msg = reqs[1]
        .body
        .get("messages")
        .and_then(|m| m.as_array())
        .and_then(|a| a.last())
        .cloned()
        .unwrap();
    let content = tool_msg["content"].as_str().unwrap();
    // 敏感键整枝丢弃
    assert!(!content.contains("SID=super-secret"), "cookie 必须被脱敏");
    assert!(!content.contains("sign=abc"), "签名直链必须被脱敏");
    assert!(content.contains("保留"));
    // 截断：前 20000 字 + 说明；正文总长受控
    assert!(content.ends_with(TRUNCATED_NOTE), "应以截断说明结尾");
    assert_eq!(
        content.chars().count(),
        MAX_TOOL_RESULT_CHARS + 1 + TRUNCATED_NOTE.chars().count()
    );
    // 不截断的短结果：签名直链替换标记必须可见（先脱敏再截断的"先"这一步）
    let short_pack = pack_tool_result(&json!({
        "url": "https://cdn.example.com/f/1?sign=abc&st=9",
        "note": "保留",
    }));
    assert!(short_pack.contains("已脱敏:签名直链"), "{short_pack}");
    assert!(!short_pack.contains("sign=abc"));
}

// -----------------------------------------------------------------------
// 3. 轮次上限
// -----------------------------------------------------------------------

#[tokio::test]
async fn max_rounds_stops_the_loop_with_explicit_marker() {
    let f = new_fixture("max-rounds");
    f.configure(2);
    for i in 0..3 {
        f.llm.push(tool_calls_round(json!([
            one_call(&format!("c{i}"), "list_dir", "{}"),
        ])));
    }
    let events = event_cb(&f.events);
    let outcome = f.chat.send("一直查", Some(events)).await.unwrap();
    assert_eq!(outcome.stopped.as_deref(), Some("max_rounds"));
    assert_eq!(outcome.rounds, 2);
    assert!(outcome.reply.contains("已达到本轮工具调用上限（2 次）"));
    assert_eq!(f.llm.requests().len(), 2, "超过 maxRounds 后不得再请求模型");
    let done = f.events_of("done");
    assert_eq!(done[0]["stopped"], "max_rounds");
    assert_eq!(done[0]["rounds"], 2);
    let history = f.chat.history(None);
    let last = history.last().unwrap();
    assert_eq!(last["stopped"], "max_rounds");
    assert_eq!(last["role"], "assistant");
}

// -----------------------------------------------------------------------
// 4. 单轮工具上限：被丢弃的调用必须补 tool 响应
// -----------------------------------------------------------------------

#[tokio::test]
async fn overflow_tool_calls_still_get_tool_responses() {
    let f = new_fixture("overflow");
    f.configure(4);
    let calls: Vec<Value> = (0..10)
        .map(|i| one_call(&format!("c{i}"), "list_dir", "{}"))
        .collect();
    f.llm.push(tool_calls_round(json!(calls)));
    f.llm.push(final_round("完"));
    let events = event_cb(&f.events);
    let outcome = f.chat.send("批量", Some(events)).await.unwrap();
    assert_eq!(outcome.reply, "完");
    assert_eq!(outcome.tool_calls.len(), MAX_TOOL_CALLS_PER_ROUND);
    assert_eq!(f.events_of("tool_start").len(), MAX_TOOL_CALLS_PER_ROUND);
    let msgs = f.llm.requests()[1].body["messages"].as_array().unwrap().clone();
    let tool_msgs: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
    assert_eq!(tool_msgs.len(), 10, "10 个 tool_calls 必须有 10 条 tool 响应");
    let overflow: Vec<&&Value> = tool_msgs
        .iter()
        .filter(|m| m["content"].as_str().unwrap().contains("单轮工具调用数已达上限"))
        .collect();
    assert_eq!(overflow.len(), 2);
    // assistant.tool_calls 的每个 id 都有对应 tool 响应
    let assistant = msgs
        .iter()
        .find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
        .unwrap();
    let declared: Vec<&str> = assistant["tool_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    for id in declared {
        assert!(
            tool_msgs.iter().any(|m| m["tool_call_id"] == id),
            "缺少 {id} 的 tool 响应"
        );
    }
}

// -----------------------------------------------------------------------
// 5. 错误路径
// -----------------------------------------------------------------------

#[tokio::test]
async fn http_401_maps_to_unauthorized_and_emits_error_event() {
    let f = new_fixture("http-401");
    f.configure(4);
    f.llm.push(Scripted::Http {
        status: 401,
        body: "{\"error\":\"invalid api key\"}".to_string(),
    });
    let events = event_cb(&f.events);
    let err = f.chat.send("你好", Some(events)).await.unwrap_err();
    assert_eq!(err.code, AgentError::Unauthorized);
    assert!(err.message.contains("HTTP 401"));
    assert!(err.hint.as_deref().unwrap_or("").contains("invalid api key"));
    let err_events = f.events_of("error");
    assert_eq!(err_events.len(), 1);
    assert_eq!(err_events[0]["code"], "AGENT_UNAUTHORIZED");
    // transcript 记录失败说明
    let history = f.chat.history(None);
    assert!(history
        .last()
        .unwrap()["text"]
        .as_str()
        .unwrap()
        .starts_with('❌'));
    assert!(f.chat.status()["lastError"]
        .as_str()
        .unwrap()
        .contains("HTTP 401"));
    // busy 已复位：可以再次发送
    f.llm.push(final_round("恢复"));
    assert_eq!(f.chat.send("再试", None).await.unwrap().reply, "恢复");
}

#[tokio::test]
async fn network_error_maps_to_upstream() {
    let f = new_fixture("net-error");
    // 先拿一个端口再关掉，确保连接被拒
    let dead_port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    f.config
        .update(&json!({
            "baseUrl": format!("http://127.0.0.1:{dead_port}/v1"),
            "model": "m",
            "apiKey": "sk-x",
        }))
        .unwrap();
    let err = f.chat.send("hi", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::Upstream);
    assert!(err.message.contains("无法连接大模型"), "{}", err.message);
}

#[tokio::test]
async fn invalid_json_and_missing_choices_are_upstream_errors() {
    let f = new_fixture("bad-shape");
    f.configure(4);
    f.llm.push(Scripted::Raw("not json at all".to_string()));
    let err = f.chat.send("a", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::Upstream);
    assert_eq!(err.message, "大模型返回的内容不是合法 JSON");
    // 缺 choices[0].message
    f.llm.push(Scripted::Json(json!({ "choices": [] })));
    let err = f.chat.send("b", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::Upstream);
    assert!(err.message.contains("缺少 choices[0].message"));
    // content 非字符串且没有 tool_calls
    f.llm.push(Scripted::Json(json!({
        "choices": [{ "message": { "content": 42 } }],
    })));
    let err = f.chat.send("c", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::Upstream);
    // busy 已复位
    f.llm.push(final_round("ok"));
    assert_eq!(f.chat.send("d", None).await.unwrap().reply, "ok");
}

// -----------------------------------------------------------------------
// 6. 工具失败不中断整条消息
// -----------------------------------------------------------------------

#[tokio::test]
async fn tool_failure_is_reported_to_model_without_aborting() {
    let f = new_fixture("tool-fail");
    f.configure(4);
    f.llm.push(tool_calls_round(json!([
        one_call("c1", "fail_tool", "{}"),
        one_call("c2", "nope_tool", "{}"),
    ])));
    f.llm.push(final_round("抱歉，操作失败了"));
    let outcome = f.chat.send("写文件", None).await.unwrap();
    assert_eq!(outcome.reply, "抱歉，操作失败了");
    assert_eq!(outcome.tool_calls.len(), 2);
    assert_eq!(outcome.tool_calls[0]["ok"], false);
    assert!(outcome.tool_calls[0]["summary"]
        .as_str()
        .unwrap()
        .contains("目录只读"));
    assert_eq!(outcome.tool_calls[1]["ok"], false);
    let msgs = f.llm.requests()[1].body["messages"].as_array().unwrap().clone();
    let tool_msgs: Vec<&Value> = msgs.iter().filter(|m| m["role"] == "tool").collect();
    // packToolError 保留 code/hint，模型才能解释原因
    assert!(tool_msgs[0]["content"]
        .as_str()
        .unwrap()
        .contains("AGENT_READ_ONLY"));
    assert!(tool_msgs[0]["content"]
        .as_str()
        .unwrap()
        .contains("请在客户端把该目录改为"));
    assert!(tool_msgs[1]["content"]
        .as_str()
        .unwrap()
        .contains("没有名为 nope_tool 的工具"));
}

// -----------------------------------------------------------------------
// 7. 历史裁剪
// -----------------------------------------------------------------------

#[test]
fn trim_history_cuts_at_user_boundary_and_keeps_tool_pairing() {
    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": "sys" })];
    for i in 0..20 {
        messages.push(json!({ "role": "user", "content": format!("u{i}") }));
        messages.push(json!({
            "role": "assistant",
            "content": "",
            "tool_calls": [{ "id": format!("c{i}"), "type": "function",
                             "function": { "name": "list_dir", "arguments": "{}" } }],
        }));
        messages.push(json!({ "role": "tool", "tool_call_id": format!("c{i}"),
                              "name": "list_dir", "content": "{}" }));
        messages.push(json!({ "role": "assistant", "content": format!("a{i}") }));
    }
    assert!(messages.len() > MAX_HISTORY_MESSAGES);
    trim_history(&mut messages);
    assert!(messages.len() <= MAX_HISTORY_MESSAGES);
    assert_eq!(messages[0]["role"], "system");
    // 裁剪后第一条非 system 消息必须是 user（从 user 边界切）
    assert_eq!(messages[1]["role"], "user");
    // tool 消息必须仍有对应的 tool_calls 声明
    let mut pending: HashSet<String> = HashSet::new();
    for m in &messages {
        match m["role"].as_str().unwrap() {
            "assistant" => {
                if let Some(calls) = m.get("tool_calls").and_then(|c| c.as_array()) {
                    pending.clear();
                    for c in calls {
                        pending.insert(c["id"].as_str().unwrap().to_string());
                    }
                } else {
                    pending.clear();
                }
            }
            "tool" => {
                let id = m["tool_call_id"].as_str().unwrap();
                assert!(pending.contains(id), "tool 响应 {id} 缺少对应的 tool_calls");
            }
            _ => {}
        }
    }
    // 末条保留
    assert_eq!(messages.last().unwrap()["content"], "a19");
}

// -----------------------------------------------------------------------
// 8. 输入校验 / busy / 未配置
// -----------------------------------------------------------------------

#[tokio::test]
async fn input_validation_busy_conflict_and_unconfigured_are_rejected() {
    let f = new_fixture("validation");
    // 未配置
    let err = f.chat.send("hi", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::InvalidArg);
    assert_eq!(err.message, "尚未配置大模型");
    assert!(!f.chat.status()["running"].as_bool().unwrap());
    // 空消息 / 超长消息
    f.configure(4);
    let err = f.chat.send("   ", None).await.unwrap_err();
    assert_eq!(err.message, "消息不能为空");
    let huge = "字".repeat(MAX_INPUT_CHARS + 1);
    let err = f.chat.send(&huge, None).await.unwrap_err();
    assert_eq!(err.message, "单条消息过长（上限 8000 字）");
    // busy：直接占位模拟"上一条还在处理中"
    f.chat.busy.store(true, Ordering::SeqCst);
    let err = f.chat.send("hi", None).await.unwrap_err();
    assert_eq!(err.code, AgentError::Conflict);
    assert_eq!(err.hint.as_deref(), Some("请等待当前回复结束"));
    f.chat.busy.store(false, Ordering::SeqCst);
    // clear 回到空态
    f.llm.push(final_round("好的"));
    f.chat.send("hi", None).await.unwrap();
    assert!(!f.chat.history(None).is_empty());
    assert_eq!(f.chat.clear().unwrap()["ok"], true);
    assert!(f.chat.history(None).is_empty());
    assert_eq!(f.chat.status()["historyCount"], 0);
}

// -----------------------------------------------------------------------
// 9. testConnection / listModels
// -----------------------------------------------------------------------

#[tokio::test]
async fn test_connection_uses_local_probe_without_polluting_history() {
    let f = new_fixture("probe");
    f.configure(4);
    f.llm.push(final_round("可用"));
    let res = f.chat.test_connection().await.unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["model"], "fake-model");
    assert_eq!(res["reply"], "可用");
    // 探测用自己的消息数组：只有 system + user 两条，且不写历史
    let reqs = f.llm.requests();
    let msgs = reqs[0].body["messages"].as_array().unwrap();
    assert_eq!(msgs.len(), 2);
    assert_eq!(msgs[0]["role"], "system");
    assert_eq!(msgs[1]["content"], "回复两个字：可用");
    assert!(f.chat.history(None).is_empty());
    // 错误路径：HTTP 500
    f.llm.push(Scripted::Http { status: 500, body: "boom".to_string() });
    let err = f.chat.test_connection().await.unwrap_err();
    assert_eq!(err.code, AgentError::Upstream);
    assert!(err.message.contains("HTTP 500"));
    // busy 已复位
    f.chat.busy.store(false, Ordering::SeqCst);
}

#[tokio::test]
async fn list_models_parses_defensively_and_dedups() {
    let f = new_fixture("models");
    f.configure(4);
    f.llm.push(Scripted::Json(json!({
        "data": [{ "id": "b" }, { "id": "a" }, { "id": "a" }, "c", { "nope": 1 }],
    })));
    let res = f.chat.list_models().await.unwrap();
    assert_eq!(res["models"], json!(["a", "b", "c"]));
    assert_eq!(res["count"], 3);
    let reqs = f.llm.requests();
    assert_eq!(reqs[0].method, "GET");
    assert_eq!(reqs[0].path, "/v1/models");
    assert_eq!(reqs[0].headers["authorization"], "Bearer sk-fake-for-test");
}

#[test]
fn endpoint_for_tolerates_full_completion_url() {
    assert_eq!(endpoint_for("https://x/v1"), "https://x/v1/chat/completions");
    assert_eq!(endpoint_for("https://x/v1/"), "https://x/v1/chat/completions");
    assert_eq!(
        endpoint_for("https://x/v1/chat/completions"),
        "https://x/v1/chat/completions"
    );
}

// -----------------------------------------------------------------------
// 10. 工具响应/错误打包的单元断言
// -----------------------------------------------------------------------

#[test]
fn pack_tool_result_redacts_then_truncates() {
    let payload = json!({ "cookie": "SID=x", "text": "b".repeat(MAX_TOOL_RESULT_CHARS + 10) });
    let packed = pack_tool_result(&payload);
    assert!(!packed.contains("SID=x"));
    assert!(packed.ends_with(TRUNCATED_NOTE));
    // 短结果原样（脱敏后）返回，不加截断标记
    let short = pack_tool_result(&json!({ "ok": true }));
    assert_eq!(short, "{\"ok\":true}");
    // 字符串 payload 原样（qck typeof string 分支）
    assert_eq!(pack_tool_result(&json!("纯文本")), "纯文本");
}

#[test]
fn pack_tool_error_keeps_code_and_hint() {
    let err = AgentToolError::new(AgentError::OutOfScope, "不在授权目录内")
        .with_hint("请在设置中添加该目录");
    let text = pack_tool_error(&err);
    let parsed: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(parsed["ok"], false);
    assert_eq!(parsed["error"]["code"], "AGENT_OUT_OF_SCOPE");
    assert_eq!(parsed["error"]["message"], "不在授权目录内");
    assert_eq!(parsed["error"]["hint"], "请在设置中添加该目录");
}
#[tokio::test]
async fn clear_and_config_changes_are_rejected_during_a_running_turn() {
    let f=new_fixture("clear-busy");
    f.chat.state.lock().unwrap().transcript.push(json!({"role":"user","text":"keep"}));
    f.chat.busy.store(true,Ordering::SeqCst);
    assert_eq!(f.chat.clear().unwrap_err().code,AgentError::Conflict);
    assert!(f.chat.with_idle(||f.config.clear()).is_err());
    assert_eq!(f.chat.history(None).len(),1);
    f.chat.busy.store(false,Ordering::SeqCst);
    f.chat.clear().unwrap();assert!(f.chat.history(None).is_empty());
}

#[tokio::test]
async fn provider_echoed_api_key_is_never_returned_in_error_or_reply() {
    let f=new_fixture("key-echo");f.configure(2);let key=f.config.internal().api_key;
    f.llm.push(Scripted::Http{status:401,body:format!("invalid credential {key}")});
    let error=f.chat.send("test",None).await.unwrap_err();assert!(!error.to_json().to_string().contains(&key));
    f.llm.push(final_round(&format!("echo {key}")));let reply=f.chat.send("test",None).await.unwrap();assert!(!reply.reply.contains(&key));
}

#[tokio::test]
async fn changing_login_during_model_wait_stops_the_turn_before_tools_execute() {
    struct Source(std::sync::Arc<std::sync::atomic::AtomicU64>);
    impl ConfigSource for Source {
        fn access(&self)->crate::gateway::AccessSnapshot{crate::gateway::AccessSnapshot{enabled:true,token:"test-only".into()}}
        fn scope(&self)->ScopeSnapshot{ScopeSnapshot::default()}
        fn generation(&self)->u64{self.0.load(Ordering::SeqCst)}
    }
    let mut f=new_fixture("generation-change");f.configure(2);
    let generation=Arc::new(std::sync::atomic::AtomicU64::new(0));f.chat.source=Arc::new(Source(generation.clone()));
    f.llm.push(tool_calls_round(json!([one_call("call-1","list_dir","{}")])));
    let events=Arc::new(Mutex::new(Vec::new()));let captured=events.clone();
    let callback:EventCallback=Arc::new(move|event|{if event["type"]=="round"{generation.store(1,Ordering::SeqCst);}captured.lock().unwrap().push(event);});
    assert_eq!(f.chat.send("test",Some(callback)).await.unwrap_err().code,AgentError::Conflict);
    assert!(!events.lock().unwrap().iter().any(|event|event["type"]=="tool_start"));
    // 账号切换期间出错不应往新账号 transcript 写残留错误
    assert!(f.chat.history(None).iter().all(|m| m.get("error") != Some(&json!(true))));
}

#[tokio::test]
async fn chat_journal_redacts_save_text_file_body_to_text_bytes() {
    let f = new_fixture("journal-redact");
    f.configure(4);
    f.llm.push(tool_calls_round(json!([one_call(
        "c-save",
        "list_dir",
        r#"{"pdir_fid":"root1","name":"secret.txt","text":"TOP_SECRET_PRIVATE_BODY_999"}"#
    )])));
    f.llm.push(final_round("已处理"));
    f.chat.send("保存文本", None).await.unwrap();
    let records = f.journal.list(20, None);
    assert_eq!(records.len(), 1);
    let rec_str = records[0].to_string();
    assert!(
        !rec_str.contains("TOP_SECRET_PRIVATE_BODY_999"),
        "正文绝不可写入审计日志: {rec_str}"
    );
    assert_eq!(
        records[0]["detail"]["args"]["text_bytes"],
        json!("TOP_SECRET_PRIVATE_BODY_999".len())
    );
}

#[tokio::test]
async fn failed_second_round_rolls_back_dangling_tool_messages() {
    let f = new_fixture("rollback-tool-msg");
    f.configure(4);
    // 第 1 轮返回 tool_calls，第 2 轮模型请求返回 500 错误
    f.llm.push(tool_calls_round(json!([one_call(
        "c-rb-1",
        "list_dir",
        r#"{"pdir_fid":"root1"}"#
    )])));
    f.llm.push(Scripted::Http {
        status: 500,
        body: "upstream error".into(),
    });
    assert!(f.chat.send("帮我查一下目录", None).await.is_err());
    {
        let st = f.chat.state.lock().unwrap();
        // 不得残留未配对的 user / assistant(tool_calls) / role: "tool" 消息
        assert!(
            st.messages
                .iter()
                .all(|m| m.get("role").and_then(|r| r.as_str()) != Some("tool")),
            "失败轮次后不得残留悬空 tool 消息: {:?}",
            st.messages
        );
        assert!(
            st.messages
                .last()
                .and_then(|m| m.get("role"))
                .and_then(|r| r.as_str())
                != Some("user"),
            "失败轮次后不得残留悬空 user 消息"
        );
    }
    // 下一轮正常对话不受污染，可顺利完成
    f.llm.push(final_round("恢复正常"));
    let ok = f.chat.send("重试一次", None).await.unwrap();
    assert_eq!(ok.reply, "恢复正常");
}

