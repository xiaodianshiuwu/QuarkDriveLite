//! 对话引擎：把用户的话交给大模型，让模型通过**既有的 Agent 工具**操作用户的网盘。
//!
//! 与 qck `src/main/agent/chat.js` 逐条对应（规格 §8.2–8.4）。
//!
//! 设计要点
//! 1. 「大脑」在用户自己的大模型服务上（OpenAI 兼容的 `/chat/completions`），客户端不内置模型。
//! 2. 模型能做的事**完全等于** MCP 外部 Agent 能做的事：都走同一份 `ToolRegistry`、
//!    同一套范围校验、同一份操作记录。对话界面不绕过任何授权检查。
//! 3. 工具结果在送给模型之前**先脱敏再截断**（带签名的直链、Cookie、token 不会外泄给第三方服务）；
//!    顺序不可反 —— 先截断会把敏感值切一半留在上下文里，再脱敏就找不到完整形态了。
//! 4. 非流式请求 + 进度事件：每次工具调用都会向界面推送事件，用户能看到"正在做什么"，
//!    而不必等整轮结束。这样实现比流式解析 SSE 可靠得多，且失败时错误位置清晰。
//! 5. 轮次上限（`maxRounds`，默认 8）、单轮工具数上限（8）与总时长上限（10 分钟），
//!    避免模型陷入无限工具循环（规格 §12.5 第 32 条：被丢弃的调用必须补 tool 响应，
//!    否则下一轮请求会被真实 OpenAI 兼容接口以 400 拒收）。

use crate::chat_config::{ChatConfig, ChatConfigManager};
use crate::gateway::ConfigSource;
use crate::journal::Journal;
use crate::policy::{AgentError, AgentToolError};
use crate::registry::{ToolContext, ToolRegistry};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc as StdArc, Mutex as StdMutex};
use std::time::{Duration, Instant};

/// 单个工具结果送给模型前的字符上限（约 5k token），避免一次列表把上下文撑爆。
pub const MAX_TOOL_RESULT_CHARS: usize = 20_000;
/// 单条工具描述的上限，防止工具清单本身过大。
pub const MAX_TOOL_DESC_CHARS: usize = 900;
/// 保留的历史消息条数上限（超出后从最早的一轮开始丢）。
pub const MAX_HISTORY_MESSAGES: usize = 60;
/// 单次 send 的总时长上限。
pub const TOTAL_TIMEOUT_MS: u64 = 10 * 60 * 1000;
/// 单轮工具调用数上限（qck 硬编码 `calls.slice(0, 8)`）。
pub const MAX_TOOL_CALLS_PER_ROUND: usize = 8;
/// 单条用户消息上限（字符）。
pub const MAX_INPUT_CHARS: usize = 8_000;
/// 被丢弃的工具调用必须补的 tool 响应内容（qck `OVERFLOW_NOTE`）。
pub const OVERFLOW_NOTE: &str = "（本条未执行：单轮工具调用数已达上限，请减少一次请求的工具数量）";
/// 结果截断时附加的说明（qck 原文）。
const TRUNCATED_NOTE: &str = "…（结果过长，已截断；如需完整内容请缩小查询范围）";

/// 进度事件回调：主进程用于推送到界面。默认空操作。
///
/// 按值传递事件对象（与 qck `onEvent(event)` 的对象语义一致）：事件本身很小，
/// 且回调可能把事件移动到 IPC 通道，借用形式反而迫使调用方再克隆一次。
pub type EventCallback = StdArc<dyn Fn(Value) + Send + Sync>;

/// 一次 send 的结果（qck send 的返回对象）。
#[derive(Debug, Clone)]
pub struct SendOutcome {
    pub reply: String,
    pub rounds: u32,
    pub tool_calls: Vec<Value>,
    /// `None` 表示模型自行收敛；`Some("max_rounds" | "timeout" | "cancelled")` 表示提前终止原因。
    pub stopped: Option<String>,
    pub ms: u64,
    pub turn_id: u64,
}

impl SendOutcome {
    pub fn to_json(&self) -> Value {
        let mut out = json!({
            "reply": self.reply,
            "rounds": self.rounds,
            "toolCalls": self.tool_calls,
            "ms": self.ms,
            "turnId": self.turn_id,
        });
        if let Some(stopped) = &self.stopped {
            out["stopped"] = json!(stopped);
        }
        out
    }
}

#[derive(Default)]
struct ChatState {
    /// 与模型交互的消息序列（OpenAI 格式）。
    messages: Vec<Value>,
    /// 给界面看的历史（用户可读，不含工具原始结果）。
    transcript: Vec<Value>,
    last_error: String,
    context_trimmed_count: usize,
}


/// busy 标志的 RAII 复位（避免每个错误分支手写复位而漏掉）。
struct BusyGuard<'a>(&'a AtomicBool);

impl Drop for BusyGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

struct CancelSlotGuard<'a>(&'a StdMutex<Option<tokio::sync::watch::Sender<bool>>>);

impl Drop for CancelSlotGuard<'_> {
    fn drop(&mut self) {
        let mut slot = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        *slot = None;
    }
}

/// 内置对话引擎。
///
/// 注意：`new()` 会创建 [`reqwest::Client`]；请在 tokio 运行时内构造与使用
/// （src-tauri 的接线发生在运行时里，测试同样在 `#[tokio::test]` 内构造）。
pub struct AgentChat {
    source: StdArc<dyn ConfigSource>,
    registry: StdArc<dyn ToolRegistry>,
    config: StdArc<ChatConfigManager>,
    journal: Option<StdArc<Journal>>,
    /// 复用同一个 Client（连接池/超时配置不再每次重建）。
    client: reqwest::Client,
    state: StdMutex<ChatState>,
    busy: AtomicBool,
    testing: AtomicBool,
    turn_seq: AtomicU64,
    cancel_tx: StdMutex<Option<tokio::sync::watch::Sender<bool>>>,
}

impl AgentChat {
    pub fn new(
        source: StdArc<dyn ConfigSource>,
        registry: StdArc<dyn ToolRegistry>,
        config: StdArc<ChatConfigManager>,
        journal: Option<StdArc<Journal>>,
    ) -> Self {
        Self {
            source,
            registry,
            config,
            journal,
            // 不用环境变量里的 HTTP(S)_PROXY：API Key 会随 Authorization 头经代理转发，
            // 而 qck（Electron/Chromium fetch）对本机回环同样直连。用户本机是 TUN 透明代理，
            // 不需要显式代理变量；需要显式代理的场景由宿主提供，不在此处隐式继承。
            client: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            state: StdMutex::new(ChatState::default()),
            busy: AtomicBool::new(false),
            testing: AtomicBool::new(false),
            turn_seq: AtomicU64::new(0),
            cancel_tx: StdMutex::new(None),
        }
    }

    pub fn cancel(&self) -> Value {
        let tx = {
            let slot = self.cancel_tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            slot.clone()
        };
        let cancelled = if let Some(tx) = tx {
            let _ = tx.send(true);
            true
        } else {
            false
        };
        json!({ "ok": true, "cancelled": cancelled })
    }

    /// 发送一条用户消息，跑完整个工具调用循环。
    pub async fn send(
        &self,
        text: &str,
        on_event: Option<EventCallback>,
    ) -> Result<SendOutcome, AgentToolError> {
        let input = text.trim().to_string();
        if input.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "消息不能为空"));
        }
        if input.chars().count() > MAX_INPUT_CHARS {
            return Err(AgentToolError::new(AgentError::InvalidArg, "单条消息过长（上限 8000 字）"));
        }
        if self.busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(AgentToolError::new(AgentError::Conflict, "上一条消息还在处理中")
                .with_hint("请等待当前回复结束"));
        }
        let _guard = BusyGuard(&self.busy);
        // busy 抢占发生在配置检查之前：与 qck 的检查顺序一致（忙时优先报 CONFLICT）。
        let cfg = self.config.internal();
        if cfg.base_url.is_empty() || cfg.api_key.is_empty() || cfg.model.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "尚未配置大模型")
                .with_hint("请在「对话」页面填写 Base URL、API Key 与模型名"));
        }
        let turn_id = self.turn_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let (tx, cancel_rx) = tokio::sync::watch::channel(false);
        {
            let mut slot = self.cancel_tx.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *slot = Some(tx);
        }
        let _cancel_guard = CancelSlotGuard(&self.cancel_tx);
        let (generation, pre_turn_len, pre_turn_messages, pre_turn_trimmed) = {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let current_gen = self.source.generation();
            st.last_error.clear();
            st.transcript.push(json!({
                "role": "user",
                "text": input,
                "at": crate::journal::now_ms(),
                "toolCalls": [],
            }));
            let sys = system_message(&cfg);
            if st.messages.first().and_then(|m| m.get("role")).and_then(|r| r.as_str()) == Some("system") {
                st.messages[0] = sys;
            } else {
                st.messages.insert(0, sys);
            }
            let pre_turn_len = st.messages.len();
            let pre_turn_messages = st.messages.clone();
            let pre_turn_trimmed = st.context_trimmed_count;
            st.messages.push(json!({ "role": "user", "content": input }));
            let drained = trim_history(&mut st.messages);
            st.context_trimmed_count = st.context_trimmed_count.saturating_add(drained);
            (current_gen, pre_turn_len, pre_turn_messages, pre_turn_trimmed)
        };
        let started = Instant::now();
        let mut tool_calls: Vec<Value> = Vec::new();
        match self.run_loop(&cfg, started, &mut tool_calls, on_event.as_ref(), generation, turn_id, cancel_rx).await {
            Ok(outcome) => Ok(outcome),
            Err(e) => {
                let still_current = {
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if self.source.generation() == generation {
                        // 回滚整轮未收敛的消息（user + 中途产生的 assistant(tool_calls)/tool），
                        // 防止 st.messages 末尾残留悬空 role:"tool" 导致下一轮被模型接口拒为 400。
                        if st.messages.len() >= pre_turn_len
                            && st.messages[..pre_turn_len] == pre_turn_messages[..]
                        {
                            st.messages.truncate(pre_turn_len);
                        } else {
                            st.messages = pre_turn_messages;
                        }
                        st.context_trimmed_count = pre_turn_trimmed;
                        st.last_error = e.message.clone();
                        st.transcript.push(json!({
                            "role": "assistant",
                            "text": format!("❌ {}", e.message),
                            "at": crate::journal::now_ms(),
                            "toolCalls": tool_calls,
                            "error": true,
                        }));
                        true
                    } else {
                        false
                    }
                };
                if still_current {
                    emit(
                        on_event.as_ref(),
                        json!({
                            "type": "error",
                            "turnId": turn_id,
                            "code": e.code.as_str(),
                            "message": e.message,
                            "hint": e.hint.clone().unwrap_or_default(),
                        }),
                    );
                }
                Err(e)
            }
        }
    }

    /// 工具调用循环（qck send 的 for 循环主体）。
    #[allow(clippy::too_many_arguments)]
    async fn run_loop(
        &self,
        cfg: &ChatConfig,
        started: Instant,
        tool_calls: &mut Vec<Value>,
        on_event: Option<&EventCallback>,
        generation: u64,
        turn_id: u64,
        mut cancel_rx: tokio::sync::watch::Receiver<bool>,
    ) -> Result<SendOutcome, AgentToolError> {
        let mut round: u32 = 0;
        let mut timed_out = false;
        let mut cancelled = false;
        'rounds: loop {
            self.ensure_generation(generation)?;
            if *cancel_rx.borrow() {
                cancelled = true;
                break 'rounds;
            }
            round += 1;
            if round > cfg.max_rounds {
                break 'rounds;
            }
            emit(on_event, json!({ "type": "round", "round": round, "maxRounds": cfg.max_rounds, "turnId": turn_id }));
            let elapsed = started.elapsed().as_millis() as u64;
            // 剩余不足 1 秒就不再发起新请求：总时长上限是硬约束。
            if TOTAL_TIMEOUT_MS.saturating_sub(elapsed) <= 1000 {
                timed_out = true;
                break 'rounds;
            }
            let remaining = TOTAL_TIMEOUT_MS - elapsed;
            let message = tokio::select! {
                _ = cancel_rx.changed() => {
                    cancelled = true;
                    break 'rounds;
                }
                res = self.call_model(cfg, remaining, generation) => res?,
            };
            self.ensure_generation(generation)?;
            let calls = message
                .get("tool_calls")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if calls.is_empty() {
                // 模型收敛：返回最终文本。
                let reply = message
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "（模型没有返回内容）".to_string());
                let ms = started.elapsed().as_millis() as u64;
                {
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.ensure_generation(generation)?;
                    st.messages.push(json!({ "role": "assistant", "content": reply }));
                    let drained = trim_history(&mut st.messages);
                    st.context_trimmed_count = st.context_trimmed_count.saturating_add(drained);
                    st.transcript.push(json!({
                        "role": "assistant",
                        "text": reply,
                        "at": crate::journal::now_ms(),
                        "toolCalls": tool_calls.clone(),
                        "rounds": round,
                        "ms": ms,
                    }));
                }
                emit(
                    on_event,
                    json!({
                        "type": "done",
                        "turnId": turn_id,
                        "reply": reply,
                        "rounds": round,
                        "toolCalls": tool_calls,
                        "ms": ms,
                    }),
                );
                return Ok(SendOutcome {
                    reply,
                    rounds: round,
                    tool_calls: tool_calls.clone(),
                    stopped: None,
                    ms,
                    turn_id,
                });
            }

            // 模型这一轮可能同时给出说明文本与工具调用，先把说明文本推给界面。
            if let Some(note) = message
                .get("content")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
            {
                emit(on_event, json!({ "type": "assistant_note", "text": note, "turnId": turn_id }));
            }

            // 回填 assistant 消息：tool_calls 的 id 必须与后续 tool 响应一一对应。
            // 无 function.name 的调用直接丢弃：回填 name:null 会被严格 OpenAI 兼容服务
            // 整轮 400，之后每轮都 400 直到上限、对话无法自愈。
            let normalized_calls: Vec<Value> = calls
                .iter()
                .filter_map(|c| {
                    let name = c
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .filter(|n| !n.trim().is_empty())?;
                    let function = c.get("function");
                    let arguments = function
                        .and_then(|f| f.get("arguments"))
                        .cloned()
                        .filter(|v| !is_falsy(v))
                        .unwrap_or_else(|| json!("{}"));
                    Some(json!({
                        "id": c.get("id").cloned().unwrap_or(Value::Null),
                        "type": "function",
                        "function": { "name": name, "arguments": arguments },
                    }))
                })
                .collect();
            {
                let mut assistant = serde_json::Map::new();
                assistant.insert("role".into(), json!("assistant"));
                // qck：`content: message.content || ''` —— null/false/空串/0 都归一为空串，
                // 否则 OpenAI 兼容接口会因 content 为 null 而 400。
                assistant.insert(
                    "content".into(),
                    message
                        .get("content")
                        .cloned()
                        .filter(|v| !is_falsy(v))
                        .unwrap_or_else(|| json!("")),
                );
                // 全部调用因缺 name 被丢弃时不写 tool_calls 键：空数组同样会被严格服务拒绝。
                if !normalized_calls.is_empty() {
                    assistant.insert("tool_calls".into(), json!(normalized_calls));
                }
                {
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.ensure_generation(generation)?;
                    st.messages.push(Value::Object(assistant));
                }
            }
            if normalized_calls.is_empty() {
                let reply = message
                    .get("content")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "模型未返回有效的工具调用或回复内容。".to_string());
                let ms = started.elapsed().as_millis() as u64;
                {
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.ensure_generation(generation)?;
                    st.transcript.push(json!({
                        "role": "assistant",
                        "text": reply,
                        "at": crate::journal::now_ms(),
                        "toolCalls": tool_calls.clone(),
                        "rounds": round,
                        "ms": ms,
                    }));
                }
                emit(
                    on_event,
                    json!({
                        "type": "done",
                        "turnId": turn_id,
                        "reply": reply,
                        "rounds": round,
                        "toolCalls": tool_calls,
                        "ms": ms,
                    }),
                );
                return Ok(SendOutcome {
                    reply,
                    rounds: round,
                    tool_calls: tool_calls.clone(),
                    stopped: None,
                    ms,
                    turn_id,
                });
            }

            // 单轮工具数量上限：防止一次返回几十个调用把上游打爆。
            let mut records: Vec<Value> = Vec::new();
            // 与 normalized_calls 同一 filter：无 function.name 的调用既不回填也不执行/补
            // tool 响应——否则会产生引用不存在 tool_call_id 的"孤儿 tool 消息"，严格
            // OpenAI 兼容服务下一轮整条 400 无法自愈。
            let executable_calls: Vec<&Value> = calls
                .iter()
                .filter(|c| {
                    c.get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|v| v.as_str())
                        .map(|n| !n.trim().is_empty())
                        .unwrap_or(false)
                })
                .collect();
            let capped_count = executable_calls.len().min(MAX_TOOL_CALLS_PER_ROUND);
            let mut aborted_at: Option<(usize, &'static str, &str)> = None;
            for (idx, call) in executable_calls.iter().take(capped_count).enumerate() {
                let name = tool_call_name(call);
                let args_raw = call
                    .get("function")
                    .and_then(|f| f.get("arguments"))
                    .cloned()
                    .unwrap_or_else(|| json!("{}"));
                let args_preview = preview_args(&args_raw);
                let elapsed_now = started.elapsed().as_millis() as u64;
                let rem = TOTAL_TIMEOUT_MS.saturating_sub(elapsed_now);
                if *cancel_rx.borrow() {
                    cancelled = true;
                    aborted_at = Some((idx, "ABORTED", "请求已手动停止"));
                    break;
                }
                if rem <= 1000 {
                    timed_out = true;
                    aborted_at = Some((idx, "TIMEOUT", "本轮已达到总时长上限"));
                    break;
                }
                emit(
                    on_event,
                    json!({
                        "type": "tool_start",
                        "turnId": turn_id,
                        "name": name,
                        "title": "",
                        "args": args_preview,
                        "callId": call.get("id").cloned().unwrap_or(Value::Null),
                    }),
                );
                let t0 = Instant::now();
                self.ensure_generation(generation)?;
                let outcome = tokio::select! {
                    _ = cancel_rx.changed() => {
                        cancelled = true;
                        Err(AgentToolError::new(AgentError::Upstream, "请求已手动停止"))
                    }
                    res = tokio::time::timeout(Duration::from_millis(rem), self.run_tool(&name, &args_raw, generation)) => {
                        match res {
                            Ok(inner) => inner,
                            Err(_) => {
                                timed_out = true;
                                Err(AgentToolError::new(AgentError::Upstream, "本轮工具执行超时"))
                            }
                        }
                    }
                };
                self.ensure_generation(generation)?;
                let ms = t0.elapsed().as_millis() as u64;
                let (ok, outcome_status, packed, summary) = match outcome {
                    Ok((payload, status)) => {
                        let packed = pack_tool_result(&payload);
                        let summary = summarize_payload(&payload);
                        (true, status, packed, summary)
                    }
                    Err(err) => {
                        let message = if err.message.is_empty() {
                            "调用失败".to_string()
                        } else {
                            err.message.clone()
                        };
                        (false, "error", pack_tool_error(&err), message)
                    }
                };
                let record = json!({
                    "name": name,
                    "title": "",
                    "ok": ok,
                    "status": outcome_status,
                    "ms": ms,
                    "summary": summary,
                    "args": args_preview,
                });
                records.push(record.clone());
                let mut end_event = record;
                end_event["type"] = json!("tool_end");
                end_event["turnId"] = json!(turn_id);
                emit(on_event, end_event);
                let call_id = call.get("id").and_then(|v| v.as_str()).map(|x| x.to_string());
                {
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.ensure_generation(generation)?;
                    st.messages
                        .push(tool_message(call_id.as_deref(), &name, packed));
                }
                if cancelled || timed_out {
                    aborted_at = Some((idx + 1, if cancelled { "ABORTED" } else { "TIMEOUT" }, "未执行"));
                    break;
                }
            }
            if let Some((start_idx, err_code, note)) = aborted_at {
                for call in executable_calls.iter().skip(start_idx) {
                    let call_id = call.get("id").and_then(|v| v.as_str()).map(|x| x.to_string());
                    let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    self.ensure_generation(generation)?;
                    st.messages.push(tool_message(
                        call_id.as_deref(),
                        &tool_call_name(call),
                        json!({
                            "ok": false,
                            "error": { "code": err_code, "message": note },
                        })
                        .to_string(),
                    ));
                }
                tool_calls.extend(records);
                let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                self.ensure_generation(generation)?;
                let drained = trim_history(&mut st.messages);
                st.context_trimmed_count = st.context_trimmed_count.saturating_add(drained);
                break 'rounds;
            }
            // ⚠️ 被丢弃的调用**必须**补一条 tool 响应：OpenAI 兼容接口要求
            // assistant.tool_calls 里每一条都有对应的 role:'tool' 消息，缺一条下一轮请求直接 400
            // （qck 测试实测抓出：保留 20 条 tool_calls 只回 8 条 tool 消息）。
            for call in executable_calls.iter().skip(MAX_TOOL_CALLS_PER_ROUND) {
                let call_id = call.get("id").and_then(|v| v.as_str()).map(|x| x.to_string());
                let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                self.ensure_generation(generation)?;
                st.messages.push(tool_message(
                    call_id.as_deref(),
                    &tool_call_name(call),
                    json!({
                        "ok": false,
                        "error": { "code": AgentError::Limit.as_str(), "message": OVERFLOW_NOTE },
                    })
                    .to_string(),
                ));
            }
            tool_calls.extend(records);
            {
                let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                self.ensure_generation(generation)?;
                let drained = trim_history(&mut st.messages);
                st.context_trimmed_count = st.context_trimmed_count.saturating_add(drained);
            }
        }

        // 达到手动停止、总时长上限或轮次上限。
        let stopped_reason = if cancelled {
            "cancelled"
        } else if timed_out {
            "timeout"
        } else {
            "max_rounds"
        };
        let reply = if cancelled {
            "本轮对话已手动停止，先停在这里。你可以继续输入新的问题或指示。".to_string()
        } else if timed_out {
            "本轮对话已达到总时长上限，先停在这里。你可以让我继续，或缩小任务范围重试。".to_string()
        } else {
            format!(
                "已达到本轮工具调用上限（{} 次），先停在这里。你可以让我继续，或缩小任务范围重试。",
                cfg.max_rounds
            )
        };
        let ms = started.elapsed().as_millis() as u64;
        {
            let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.ensure_generation(generation)?;
            st.messages.push(json!({ "role": "assistant", "content": reply }));
            let drained = trim_history(&mut st.messages);
            st.context_trimmed_count = st.context_trimmed_count.saturating_add(drained);
            st.transcript.push(json!({
                "role": "assistant",
                "text": reply,
                "at": crate::journal::now_ms(),
                "toolCalls": tool_calls.clone(),
                "stopped": stopped_reason,
                "ms": ms,
            }));
        }
        emit(
            on_event,
            json!({
                "type": "done",
                "turnId": turn_id,
                "reply": reply,
                "rounds": round.min(cfg.max_rounds),
                "toolCalls": tool_calls,
                "stopped": stopped_reason,
                "ms": ms,
            }),
        );
        Ok(SendOutcome {
            reply,
            rounds: round.min(cfg.max_rounds),
            tool_calls: tool_calls.clone(),
            stopped: Some(stopped_reason.to_string()),
            ms,
            turn_id,
        })
    }

    /// 发起一次模型请求，返回 `choices[0].message`。
    async fn call_model(
        &self,
        cfg: &ChatConfig,
        remaining_ms: u64,
        generation: u64,
    ) -> Result<Value, AgentToolError> {
        let messages = {
            let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            self.ensure_generation(generation)?;
            st.messages.clone()
        };
        self.call_model_with(cfg, &messages, remaining_ms).await
    }

    /// 用指定消息序列发起一次模型请求（探测/测试连接与正式对话共用同一条请求路径）。
    async fn call_model_with(
        &self,
        cfg: &ChatConfig,
        messages: &[Value],
        remaining_ms: u64,
    ) -> Result<Value, AgentToolError> {
        if cfg.base_url.is_empty() || cfg.api_key.is_empty() || cfg.model.is_empty() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "尚未配置大模型")
                .with_hint("请在「对话」页面填写 Base URL、API Key 与模型名"));
        }
        let timeout_ms = remaining_ms.min(cfg.timeout_ms).max(1000);
        let body = json!({
            "model": cfg.model,
            "messages": messages,
            "tools": self.openai_tools(),
            "tool_choice": "auto",
            "temperature": cfg.temperature,
            // 非流式：比解析 SSE 可靠，失败时错误位置清晰；进度靠事件推送。
            "stream": false,
        });
        let response = self
            .client
            .post(endpoint_for(&cfg.base_url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", cfg.api_key))
            .timeout(Duration::from_millis(timeout_ms))
            .json(&body)
            .send()
            .await
            .map_err(|e| {
                let hint = "请检查 Base URL、网络和代理设置";
                if e.is_timeout() {
                    let secs = ((timeout_ms as f64) / 1000.0).round() as u64;
                    AgentToolError::new(
                        AgentError::Upstream,
                        format!("大模型请求超时（{secs} 秒）"),
                    )
                    .with_hint(hint)
                } else {
                    AgentToolError::new(AgentError::Upstream, format!("无法连接大模型：{e}"))
                        .with_hint(hint)
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            // 错误响应里通常含服务端说明（例如 key 无效、模型名不存在），带给用户便于排查。
            let detail = String::from_utf8_lossy(&read_model_body(response,64*1024).await?).replace(&cfg.api_key,"[已脱敏]");
            let detail: String = detail.chars().take(500).collect();
            let code = if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                AgentError::Unauthorized
            } else {
                AgentError::Upstream
            };
            let hint = if detail.trim().is_empty() {
                "请检查 API Key、模型名与账户额度".to_string()
            } else {
                sanitize_text(&detail)
            };
            return Err(
                AgentToolError::new(code, format!("大模型返回 HTTP {}", status.as_u16()))
                    .with_hint(hint),
            );
        }
        let bytes=read_model_body(response,4*1024*1024).await?;
        let mut json: Value = serde_json::from_slice(&bytes).map_err(|_| {
            AgentToolError::new(AgentError::Upstream, "大模型返回的内容不是合法 JSON")
        })?;
        redact_known_secret(&mut json,&cfg.api_key);
        let message = json
            .get("choices")
            .and_then(|c| c.as_array())
            .and_then(|a| a.first())
            .and_then(|c| c.get("message"));
        let Some(message) = message else {
            return Err(AgentToolError::new(
                AgentError::Upstream,
                "大模型返回结构不符合预期（缺少 choices[0].message）",
            )
            .with_hint("确认 Base URL 指向兼容 OpenAI 的接口"));
        };
        let has_content = message.get("content").map(|v| v.is_string()).unwrap_or(false);
        let has_calls = message.get("tool_calls").map(|v| v.is_array()).unwrap_or(false);
        if !has_content && !has_calls {
            return Err(AgentToolError::new(
                AgentError::Upstream,
                "大模型返回结构不符合预期（缺少 choices[0].message）",
            )
            .with_hint("确认 Base URL 指向兼容 OpenAI 的接口"));
        }
        Ok(message.clone())
    }

    /// 执行一次工具调用（与外部 Agent 走**完全相同**的路径：同一 registry、同一范围校验）。
    ///
    /// 早退分支返回 `Err(AgentToolError)`（而不是把错误塞进 payload）：
    /// 上层统一用 [`pack_tool_error`] 打包，这样 code/hint 才不会丢。
    async fn run_tool(&self, name: &str, raw_args: &Value, generation: u64) -> Result<(Value, &'static str), AgentToolError> {
        let tools = self.registry.tools();
        let tool_name = match tools.iter().find(|t| t.name == name) {
            Some(t) => t.name,
            None => {
                return Err(AgentToolError::new(
                    AgentError::NotFound,
                    format!("没有名为 {name} 的工具"),
                ))
            }
        };
        let mut args = raw_args.clone();
        if let Some(s) = args.as_str() {
            let text = if s.trim().is_empty() { "{}" } else { s };
            match serde_json::from_str::<Value>(text) {
                Ok(v) => args = v,
                Err(_) => {
                    return Err(AgentToolError::new(
                        AgentError::InvalidArg,
                        "工具参数不是合法 JSON",
                    ))
                }
            }
        }
        if !args.is_object() {
            return Err(AgentToolError::new(AgentError::InvalidArg, "工具参数必须是对象"));
        }
        let started = Instant::now();
        let ctx = ToolContext {
            // 对话路径的 actor 固定 'chat'（qck `tool.handler(args, {signal, source:'chat'})` + 审计 actor:'chat'）。
            actor: "chat".to_string(),
            generation,
            scope: self.source.scope(),
        };
        let result = self.registry.call_tool(&ctx, tool_name, &args).await;
        let ms = started.elapsed().as_millis() as u64;
        let args_summary = crate::gateway::summarize_args(&args);
        match result {
            Ok(v) => {
                let normalized = if v.is_null() { json!({ "ok": true }) } else { v };
                let outcome_status = crate::tools::classify_tool_outcome(&normalized);
                self.audit(
                    "tool_call",
                    tool_name,
                    "chat",
                    outcome_status,
                    &json!({ "ms": ms, "args": args_summary }),
                );
                Ok((normalized, outcome_status))
            }
            Err(e) => {
                // 工具失败不让整条消息失败：错误会被打包成 tool 消息让模型自我纠正。
                self.audit(
                    "tool_call",
                    tool_name,
                    "chat",
                    "error",
                    &json!({
                        "ms": ms,
                        "code": e.code.as_str(),
                        "message": e.message,
                        "args": args_summary,
                    }),
                );
                Err(e)
            }
        }
    }

    fn audit(&self, kind: &str, tool: &str, actor: &str, result: &str, detail: &Value) {
        if let Some(journal) = &self.journal {
            // 审计失败不能影响对话本身（Journal::append 本身静默，但保持与 qck 一致的边界）。
            journal.append(kind, tool, actor, result, &Value::Null, detail);
        }
    }

    /// 工具清单 → OpenAI `tools` 格式（19+1 个工具全量交给模型）。
    ///
    /// qck 的 description 是 `[title, description].filter(Boolean).join('：')`；
    /// Rust 的 [`crate::registry::ToolDef`] 没有 title 字段，直接使用 description
    /// （宿主接线时把中文标题写进 description 即可保持模型可读性）。
    fn openai_tools(&self) -> Vec<Value> {
        self.registry
            .tools()
            .iter()
            .map(|t| {
                let mut description = t.description.to_string();
                if description.chars().count() > MAX_TOOL_DESC_CHARS {
                    description = format!(
                        "{}…",
                        description.chars().take(MAX_TOOL_DESC_CHARS).collect::<String>()
                    );
                }
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": description,
                        "parameters": t.parameters,
                    },
                })
            })
            .collect()
    }

    fn resolve_probe_config(&self, overrides: Option<&Value>) -> Result<ChatConfig, AgentToolError> {
        let mut cfg = self.config.internal();
        let stored_origin = reqwest::Url::parse(&cfg.base_url)
            .ok()
            .map(|u| (u.scheme().to_string(), u.host_str().unwrap_or("").to_ascii_lowercase(), u.port_or_known_default()));
        let mut base_origin_changed = false;
        let mut explicit_key_provided = false;
        if let Some(ov) = overrides.and_then(|v| v.as_object()) {
            if let Some(base_val) = ov.get("baseUrl").filter(|v| {
                v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(false)
            }) {
                let next_base = crate::chat_config::normalize_base_url(Some(base_val))?;
                let next_origin = reqwest::Url::parse(&next_base)
                    .ok()
                    .map(|u| (u.scheme().to_string(), u.host_str().unwrap_or("").to_ascii_lowercase(), u.port_or_known_default()));
                if stored_origin.is_some() && next_origin != stored_origin {
                    base_origin_changed = true;
                }
                cfg.base_url = next_base;
            }
            if let Some(key_s) = ov.get("apiKey").and_then(|v| v.as_str()) {
                let trimmed: String = key_s
                    .trim()
                    .chars()
                    .take(crate::chat_config::MAX_KEY)
                    .collect();
                if !trimmed.is_empty() {
                    cfg.api_key = trimmed;
                    explicit_key_provided = true;
                }
            }
            if base_origin_changed && !explicit_key_provided {
                // Never forward a saved API key to a different provider host during probe/test.
                cfg.api_key.clear();
            }
            if let Some(model_s) = ov.get("model").and_then(|v| v.as_str()) {
                let trimmed: String = model_s
                    .trim()
                    .chars()
                    .take(crate::chat_config::MAX_MODEL)
                    .collect();
                if !trimmed.is_empty() {
                    cfg.model = trimmed;
                }
            }
        }
        Ok(cfg)
    }

    /// 配置自检：发一条最小请求，确认 URL / Key / 模型名都能用。
    pub async fn test_connection(&self) -> Result<Value, AgentToolError> {
        self.test_connection_with(None).await
    }

    pub async fn test_connection_with(&self, overrides: Option<&Value>) -> Result<Value, AgentToolError> {
        if self.testing.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err(AgentToolError::new(
                AgentError::Conflict,
                "正在测试模型连接，请稍候",
            ));
        }
        let _guard = BusyGuard(&self.testing);
        let cfg = self.resolve_probe_config(overrides)?;
        let probe = vec![
            system_message(&cfg),
            json!({ "role": "user", "content": "回复两个字：可用" }),
        ];
        let message = self.call_model_with(&cfg, &probe, cfg.timeout_ms.min(30_000)).await?;
        let text = message
            .get("content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        let reply = if text.is_empty() {
            "（无文本内容，但接口可用）".to_string()
        } else {
            text.chars().take(80).collect()
        };
        Ok(json!({ "ok": true, "model": cfg.model, "reply": reply }))
    }

    /// 拉取模型列表（OpenAI 兼容的 `GET <base>/models`）。
    pub async fn list_models(&self) -> Result<Value, AgentToolError> {
        self.list_models_with(None).await
    }

    pub async fn list_models_with(&self, overrides: Option<&Value>) -> Result<Value, AgentToolError> {
        let cfg = self.resolve_probe_config(overrides)?;
        if cfg.base_url.is_empty() || cfg.api_key.is_empty() {
            return Err(AgentToolError::new(
                AgentError::InvalidArg,
                "请先填写 Base URL 与 API Key，再获取模型列表",
            ));
        }
        let url = models_endpoint_for(&cfg.base_url);
        let response = self
            .client
            .get(&url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {}", cfg.api_key))
            .timeout(Duration::from_millis(20_000))
            .send()
            .await
            .map_err(|e| {
                let hint = "请检查 Base URL 与网络";
                if e.is_timeout() {
                    AgentToolError::new(AgentError::Upstream, "获取模型列表超时").with_hint(hint)
                } else {
                    AgentToolError::new(AgentError::Upstream, format!("无法连接模型服务：{e}"))
                        .with_hint(hint)
                }
            })?;
        let status = response.status();
        if !status.is_success() {
            let detail = String::from_utf8_lossy(&read_model_body(response,64*1024).await?).replace(&cfg.api_key,"[已脱敏]");
            let detail: String = detail.chars().take(300).collect();
            let code = if status == reqwest::StatusCode::UNAUTHORIZED
                || status == reqwest::StatusCode::FORBIDDEN
            {
                AgentError::Unauthorized
            } else {
                AgentError::Upstream
            };
            let hint = if detail.trim().is_empty() {
                "请检查 API Key 是否正确".to_string()
            } else {
                sanitize_text(&detail)
            };
            return Err(
                AgentToolError::new(code, format!("获取模型列表失败（HTTP {}）", status.as_u16()))
                    .with_hint(hint),
            );
        }
        let bytes=read_model_body(response,4*1024*1024).await?;
        let mut json: Value = serde_json::from_slice(&bytes).map_err(|_| {
            AgentToolError::new(AgentError::Upstream, "模型列表响应不是合法 JSON")
        })?;
        redact_known_secret(&mut json,&cfg.api_key);
        let arr = if let Some(a) = json.as_array() {
            a.clone()
        } else {
            json.get("data").and_then(|d| d.as_array()).cloned().unwrap_or_default()
        };
        let mut seen: HashSet<String> = HashSet::new();
        let mut models: Vec<String> = Vec::new();
        for item in arr {
            let id = match &item {
                Value::String(s) => s.clone(),
                Value::Object(o) => {
                    o.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string()
                }
                _ => String::new(),
            };
            let trimmed = id.trim().to_string();
            if trimmed.is_empty() || !seen.insert(trimmed.clone()) {
                continue;
            }
            models.push(trimmed);
        }
        models.sort();
        Ok(json!({ "models": models, "count": models.len() }))
    }

    /// 状态：配置快照 + 运行态 + 授权范围摘要（只回数量，不回具体路径）。
    pub fn status(&self) -> Value {
        let (last_error, history_count, trimmed_count) = {
            let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            (st.last_error.clone(), st.transcript.len(), st.context_trimmed_count)
        };
        let scope = self.source.scope();
        let mut out = self.config.snapshot();
        out["running"] = json!(self.busy.load(Ordering::SeqCst));
        out["lastError"] = json!(last_error);
        out["historyCount"] = json!(history_count);
        out["contextTrimmed"] = json!(trimmed_count > 0);
        out["contextTrimmedCount"] = json!(trimmed_count);
        out["sessionGeneration"] = json!(self.source.generation());
        out["toolCount"] = json!(self.registry.tools().len());
        out["scope"] = json!({
            "writeMode": scope.write_mode,
            "allowDelete": scope.allow_delete,
            "remoteRootCount": scope.remote_roots.len(),
            "localWriteRootCount": scope.local_write_roots.len(),
        });
        out
    }

    /// 界面历史（最近 `limit` 条，默认 100，clamp 1..500）。
    pub fn history(&self, limit: Option<usize>) -> Vec<Value> {
        // qck: `Math.max(1, Math.min(500, Number(limit) || 100))` —— 0/缺失都回落到 100。
        let n = match limit {
            None | Some(0) => 100,
            Some(n) => n.clamp(1, 500),
        };
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let start = st.transcript.len().saturating_sub(n);
        st.transcript[start..].to_vec()
    }

    /// 分页历史（支持向前翻页，返回元信息与截断计数）。
    pub fn history_page(&self, limit: Option<usize>, before: Option<usize>) -> Value {
        let n = match limit {
            None | Some(0) => 100,
            Some(n) => n.clamp(1, 500),
        };
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let total = st.transcript.len();
        let end = before.unwrap_or(total).min(total);
        let start = end.saturating_sub(n);
        json!({
            "items": st.transcript[start..end].to_vec(),
            "total": total,
            "hasMore": start > 0,
            "nextBefore": start,
            "contextTrimmed": st.context_trimmed_count > 0,
            "contextTrimmedCount": st.context_trimmed_count,
        })
    }

    fn ensure_generation(&self,generation:u64)->Result<(),AgentToolError> {
        if self.source.generation()!=generation {return Err(AgentToolError::new(AgentError::Conflict,"账号已切换，本轮对话已停止，请重新发送"));}
        Ok(())
    }
    pub fn with_idle<T>(&self,action:impl FnOnce()->Result<T,AgentToolError>)->Result<T,AgentToolError> {
        self.busy.compare_exchange(false,true,Ordering::SeqCst,Ordering::SeqCst).map_err(|_|AgentToolError::new(AgentError::Conflict,"对话正在处理中，请等待结束后再修改或清空"))?;
        let _guard=BusyGuard(&self.busy);action()
    }
    pub fn clear(&self)->Result<Value,AgentToolError> {
        self.with_idle(||{let mut st=self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);st.messages.clear();st.transcript.clear();st.last_error.clear();st.context_trimmed_count=0;Ok(json!({"ok":true}))})
    }

    /// 账号登出或切换时无条件清空对话上下文与界面历史并立即取消在途回合，
    /// 防止旧账号的慢模型请求阻塞新账号。
    pub fn reset_for_account_change(&self) {
        self.cancel();
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.messages.clear();
        st.transcript.clear();
        st.last_error.clear();
        st.context_trimmed_count = 0;
    }

}

fn redact_known_secret(value:&mut Value,key:&str) {
    if key.is_empty(){return;}
    match value {Value::String(s)=>*s=s.replace(key,"[已脱敏]"),Value::Array(a)=>for v in a{redact_known_secret(v,key)},Value::Object(o)=>for v in o.values_mut(){redact_known_secret(v,key)},_=>{}}
}
async fn read_model_body(mut response:reqwest::Response,limit:usize)->Result<Vec<u8>,AgentToolError> {
    if response.content_length().is_some_and(|n|n>limit as u64){return Err(AgentToolError::new(AgentError::Upstream,"大模型响应超过大小限制"));}
    let mut body=Vec::new();
    while let Some(chunk)=response.chunk().await.map_err(|_|AgentToolError::new(AgentError::Upstream,"读取大模型响应失败"))? {
        if body.len()+chunk.len()>limit{return Err(AgentToolError::new(AgentError::Upstream,"大模型响应超过大小限制"));}
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

// ---------------------------------------------------------------------------
// 纯函数（可独立单测）
// ---------------------------------------------------------------------------

/// OpenAI 兼容端点拼接：兼容用户直接填到 `/chat/completions` 的情况（不重复拼接）。
pub fn endpoint_for(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

pub fn models_endpoint_for(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/models") {
        base.to_string()
    } else if let Some(prefix) = base.strip_suffix("/chat/completions") {
        format!("{}/models", prefix.trim_end_matches('/'))
    } else {
        format!("{base}/models")
    }
}

fn system_message(cfg: &ChatConfig) -> Value {
    json!({
        "role": "system",
        "content": format!(
            "{}\n（授权范围由客户端在每次工具调用时强制校验，你无法绕过。）",
            cfg.system_prompt
        ),
    })
}

/// 历史裁剪：总是保留 system，且从"用户消息"处切开，保证 tool 消息与其 tool_calls 配对完整。
///
/// 为什么必须从 user 边界切：assistant(tool_calls) 与紧随其后的 tool 响应是一组；
/// 若按条数硬切，可能切出"有 tool 响应、没有调用声明"的残段，下一轮请求会被真实
/// OpenAI 兼容接口以 400 拒收（规格 §12.5 第 33 条）。
fn trim_history(messages: &mut Vec<Value>) -> usize {
    if messages.len() <= MAX_HISTORY_MESSAGES {
        return 0;
    }
    let head_len = if messages
        .first()
        .and_then(|m| m.get("role"))
        .and_then(|r| r.as_str())
        == Some("system")
    {
        1
    } else {
        0
    };
    let mut rest: Vec<Value> = messages.split_off(head_len);
    let mut drained = 0usize;
    while rest.len() > MAX_HISTORY_MESSAGES - head_len - 1 {
        // 找到下一个 user 消息作为新的起点（i > 0 保证至少保留一条）。
        let idx = rest
            .iter()
            .enumerate()
            .skip(1)
            .find(|(_, m)| m.get("role").and_then(|r| r.as_str()) == Some("user"))
            .map(|(i, _)| i);
        match idx {
            Some(i) if i > 0 => {
                rest.drain(0..i);
                drained += i;
            }
            _ => break,
        }
    }
    // messages 此时只剩 head（可能为空），拼回裁剪后的 rest。
    messages.extend(rest);
    drained
}

fn is_falsy(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Bool(b) => !*b,
        Value::String(s) => s.is_empty(),
        Value::Number(n) => n.as_f64().map(|f| f == 0.0).unwrap_or(false),
        _ => false,
    }
}

fn tool_call_name(call: &Value) -> String {
    call.get("function")
        .and_then(|f| f.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

/// 事件里的参数预览：字符串截 400 加省略号，对象原样（qck `argsPreview` 语义）。
fn preview_args(raw: &Value) -> Value {
    match raw {
        Value::String(s) if s.chars().count() > 400 => {
            json!(format!("{}…", s.chars().take(400).collect::<String>()))
        }
        other => other.clone(),
    }
}

/// 工具结果打包成模型可读文本：**先脱敏（journal::redact）再截断**。
///
/// 这一步是必须的：工具结果里可能带夸克的签名下载直链或会话参数，
/// 它们不应该被发送到第三方大模型服务，也不该留在对话上下文里。
/// 体积截断统一由 [`MAX_TOOL_RESULT_CHARS`] 负责（journal 的 sanitize 是给日志用的 600 字符版，
/// 会把 JSON 切成非法文本，模型永远拿不到完整列表）。
/// role:'tool' 消息。id 缺失时省略 tool_call_id 字段（qck 语义：undefined 被
/// JSON.stringify 丢弃；显式 null 会被严格 OpenAI 兼容服务拒绝为 400）。
fn tool_message(tool_call_id: Option<&str>, name: &str, content: String) -> Value {
    #![allow(clippy::needless_pass_by_value)]
    let mut obj = serde_json::Map::new();
    obj.insert("role".into(), json!("tool"));
    if let Some(id) = tool_call_id {
        obj.insert("tool_call_id".into(), json!(id));
    }
    obj.insert("name".into(), json!(name));
    obj.insert("content".into(), json!(content));
    Value::Object(obj)
}

pub fn pack_tool_result(payload: &Value) -> String {
    let redacted = crate::journal::redact(payload);
    let mut text = match &redacted {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_else(|_| other.to_string()),
    };
    if text.chars().count() > MAX_TOOL_RESULT_CHARS {
        let preserved = extract_preserved_plan_meta(&redacted);
        let head_budget = if let Some(ref meta) = preserved {
            MAX_TOOL_RESULT_CHARS.saturating_sub(meta.chars().count() + 1)
        } else {
            MAX_TOOL_RESULT_CHARS
        };
        let head: String = text.chars().take(head_budget).collect();
        text = match preserved {
            Some(meta) => format!("{meta}\n{head}\n{TRUNCATED_NOTE}"),
            None => format!("{head}\n{TRUNCATED_NOTE}"),
        };
    }
    text
}

fn extract_preserved_plan_meta(v: &Value) -> Option<String> {
    let obj = v.as_object()?;
    let plan_obj = obj.get("plan").and_then(|p| p.as_object());
    let pick = |k: &str| {
        obj.get(k)
            .or_else(|| plan_obj.and_then(|p| p.get(k)))
            .cloned()
    };
    let plan_id = pick("plan_id")?;
    let mut meta = serde_json::Map::new();
    meta.insert("_preserved_meta".into(), json!(true));
    meta.insert("plan_id".into(), plan_id);
    for k in ["revision", "content_hash", "status", "summary", "entries_total"] {
        if let Some(val) = pick(k) {
            meta.insert(k.into(), val);
        }
    }
    serde_json::to_string(&Value::Object(meta)).ok()
}

/// 工具失败时送给模型的结构化说明（保留 code/hint，让模型能解释原因）。
pub fn pack_tool_error(err: &AgentToolError) -> String {
    // raw_code（白名单上游语义）优先：模型据此判断是否该提示重新登录。
    let code_out = err
        .raw_code
        .clone()
        .unwrap_or_else(|| err.code.as_str().to_string());
    let mut error = json!({ "code": code_out, "message": err.message });
    if let Some(hint) = &err.hint {
        error["hint"] = json!(hint);
    }
    if let Some(detail) = &err.upstream_message {
        error["detail"] = json!(detail);
    }
    pack_tool_result(&json!({ "ok": false, "error": error }))
}

/// `tool_end` 事件的摘要：压平空白后截 160 字符。
fn summarize_payload(payload: &Value) -> String {
    let packed = pack_tool_result(payload);
    let collapsed: String = packed.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 160 {
        format!("{}…", collapsed.chars().take(160).collect::<String>())
    } else {
        collapsed
    }
}

/// 面向提示文本的脱敏：复用 journal 的字符串脱敏规则（截断 600），返回纯文本。
fn sanitize_text(text: &str) -> String {
    match crate::journal::sanitize(&Value::String(text.to_string())) {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

fn emit(cb: Option<&EventCallback>, event: Value) {
    if let Some(cb) = cb {
        // 回调（宿主 emit_to 包装）panic 不应炸掉整次对话/调用：
        // 隔离在 catch_unwind 内，事件丢失优于整个 qk_call 失败。
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb(event)));
        if result.is_err() {
            eprintln!("[agent] 对话事件回调 panic（已隔离）");
        }
    }
}


#[cfg(test)]
#[path = "chat_tests.rs"]
mod tests;
