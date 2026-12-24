//! OpenRouter SSE streaming client with client-side model failover.
//!
//! The request advertises the full fallback chain via OpenRouter's `models` array, and the client
//! additionally fails over on HTTP `429`/`500`/`502`/`503`/`504`, emitting `DaemonEvent::FallbackNotice`
//! for each switch. `delta.reasoning`, `delta.reasoning_content`, and inline ` thinking…</think>`
//! blocks all stream out as `DaemonEvent::ThinkingDelta`.
//!
//! Two watchdogs bound every model response:
//! * **idle** (`KENNARI_STREAM_TIMEOUT_S`, default 60s): measured on *progress* — a content,
//!   reasoning or tool-call delta (or the usage chunk) — not on raw bytes, so SSE keep-alive
//!   comments (`: OPENROUTER PROCESSING`) can no longer keep a dead stream alive forever. An idle
//!   stall fails over to the next model in the chain.
//! * **wall clock** (`KENNARI_TURN_TIMEOUT_S`, default 180s): a hard deadline for one complete
//!   model response across all failover attempts. Hitting it is terminal ([`TurnTimedOut`]).

use crate::config::Config;
use crate::context;
use anyhow::{Context, Result};
use futures_util::StreamExt;
use kennari_protocol::DaemonEvent;
use serde_json::{json, Value};
use tokio::sync::mpsc::UnboundedSender;
use tokio_util::sync::CancellationToken;

/// Returned (as the `anyhow` root cause) when a turn is cancelled mid-request or mid-stream.
#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("turn cancelled")
    }
}
impl std::error::Error for Cancelled {}

/// Returned when the provider sent no bytes for the idle timeout (stream stalled mid-token, or the
/// response headers never arrived).
#[derive(Debug)]
pub struct StreamStalled(pub u64);

impl std::fmt::Display for StreamStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "stream stalled: no tokens for {}s", self.0)
    }
}
impl std::error::Error for StreamStalled {}

/// Returned when one model response did not complete within the wall-clock turn timeout, even
/// though bytes (or tokens) may still have been trickling in. Terminal: never failed over.
#[derive(Debug)]
pub struct TurnTimedOut(pub u64);

impl std::fmt::Display for TurnTimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "turn timed out: no complete response within {}s", self.0)
    }
}
impl std::error::Error for TurnTimedOut {}

/// Default idle (no-progress) timeout; `KENNARI_STREAM_TIMEOUT_S` overrides it.
pub const DEFAULT_STREAM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
/// Default wall-clock limit for one model response; `KENNARI_TURN_TIMEOUT_S` overrides it.
pub const DEFAULT_TURN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(180);

/// Parse a positive whole number of seconds, else fall back to `default`.
fn secs_or(raw: Option<String>, default: std::time::Duration) -> std::time::Duration {
    raw.and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|v| *v > 0)
        .map(std::time::Duration::from_secs)
        .unwrap_or(default)
}

/// Idle timeout from `KENNARI_STREAM_TIMEOUT_S` (positive seconds), else the default.
pub fn stream_timeout_from_env() -> std::time::Duration {
    secs_or(std::env::var("KENNARI_STREAM_TIMEOUT_S").ok(), DEFAULT_STREAM_TIMEOUT)
}

/// Wall-clock turn timeout from `KENNARI_TURN_TIMEOUT_S` (positive seconds), else the default.
pub fn turn_timeout_from_env() -> std::time::Duration {
    secs_or(std::env::var("KENNARI_TURN_TIMEOUT_S").ok(), DEFAULT_TURN_TIMEOUT)
}

/// Whether `e` is a [`Cancelled`] error.
pub fn is_cancelled(e: &anyhow::Error) -> bool {
    e.downcast_ref::<Cancelled>().is_some()
}

/// One tool call the model asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// The final assistant turn: answer text, reasoning, and any requested tool calls.
#[derive(Debug, Clone, Default)]
pub struct AssistantTurn {
    pub content: String,
    pub reasoning: String,
    pub tool_calls: Vec<ToolCall>,
    /// Total tokens the provider reported for the request (0 when unknown).
    pub used_tokens: usize,
    /// Prompt / completion / reasoning token breakdown (0 when unknown).
    pub prompt_tokens: usize,
    pub completion_tokens: usize,
    pub reasoning_tokens: usize,
}

/// Whether an HTTP status warrants failing over to the next model in the chain.
pub fn should_failover(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

/// Splits a streamed assistant answer into ` thinking…</think>` reasoning and plain answer text,
/// holding partial tags across chunk boundaries so `</think>` is never emitted as literal text.
#[derive(Default)]
struct ThinkSplitter {
    buf: String,
    in_think: bool,
}

/// Opening/closing reasoning tags, built from parts so the angle brackets can never be lost.
const THINK_OPEN: &str = concat!("<", "think", ">");
const THINK_CLOSE: &str = concat!("</", "think", ">");

impl ThinkSplitter {
    fn feed(&mut self, chunk: &str) -> (String, String) {
        self.buf.push_str(chunk);
        let mut thinking = String::new();
        let mut answer = String::new();
        loop {
            if self.in_think {
                if let Some(pos) = self.buf.find(THINK_CLOSE) {
                    thinking.push_str(&self.buf[..pos]);
                    self.buf.drain(..pos + THINK_CLOSE.len());
                    self.in_think = false;
                } else {
                    let safe = held_suffix(&self.buf, THINK_CLOSE);
                    let emit = self.buf.len() - safe;
                    thinking.push_str(&self.buf[..emit]);
                    self.buf.drain(..emit);
                    break;
                }
            } else if let Some(pos) = self.buf.find(THINK_OPEN) {
                answer.push_str(&self.buf[..pos]);
                self.buf.drain(..pos + THINK_OPEN.len());
                self.in_think = true;
            } else {
                let safe = held_suffix(&self.buf, THINK_OPEN);
                let emit = self.buf.len() - safe;
                answer.push_str(&self.buf[..emit]);
                self.buf.drain(..emit);
                break;
            }
        }
        (thinking, answer)
    }

    /// Flush whatever remains at end-of-stream.
    fn finish(&mut self) -> (String, String) {
        if self.in_think {
            let t = std::mem::take(&mut self.buf);
            (t, String::new())
        } else {
            let a = std::mem::take(&mut self.buf);
            (String::new(), a)
        }
    }
}

/// Length of the trailing substring of `buf` that could still be the start of `tag`.
/// Only cuts on UTF-8 character boundaries: a chunk ending in a multibyte character (`—`, `…`,
/// CJK) used to panic here, killing the turn task before its terminator — the UI then sat in
/// `thinking` forever with the drafted answer on screen.
fn held_suffix(buf: &str, tag: &str) -> usize {
    let max = buf.len().min(tag.len() - 1);
    for l in (1..=max).rev() {
        let start = buf.len() - l;
        if buf.is_char_boundary(start) && tag.starts_with(&buf[start..]) {
            return l;
        }
    }
    0
}

pub struct LlmClient {
    http: reqwest::Client,
    config: Config,
    /// Max time without stream *progress* (a delta, not a keep-alive) before failing over.
    idle: std::time::Duration,
    /// Hard wall-clock limit for one complete model response (all failover attempts).
    turn_timeout: std::time::Duration,
    /// Cap on a turn's prompt tokens (`KENNARI_TURN_CTX_BUDGET`).
    turn_budget: usize,
}

impl LlmClient {
    pub fn new(config: Config) -> Self {
        Self {
            http: reqwest::Client::new(),
            config,
            idle: stream_timeout_from_env(),
            turn_timeout: turn_timeout_from_env(),
            turn_budget: context::turn_budget_from_env(),
        }
    }

    /// Override the wall-clock turn timeout (tests).
    #[allow(dead_code)]
    pub fn with_turn_timeout(mut self, limit: std::time::Duration) -> Self {
        self.turn_timeout = limit;
        self
    }

    /// The error for a watchdog that fired: the wall clock wins once the deadline has passed.
    fn expired(&self, deadline: tokio::time::Instant) -> anyhow::Error {
        if tokio::time::Instant::now() >= deadline {
            TurnTimedOut(self.turn_timeout.as_secs()).into()
        } else {
            StreamStalled(self.idle.as_secs()).into()
        }
    }

    /// Override the idle timeout (tests).
    #[allow(dead_code)]
    pub fn with_stream_timeout(mut self, idle: std::time::Duration) -> Self {
        self.idle = idle;
        self
    }

    /// Override the per-turn prompt cap (tests).
    #[cfg(test)]
    pub fn with_turn_budget(mut self, tokens: usize) -> Self {
        self.turn_budget = tokens;
        self
    }

    /// Prompt tokens one request may use, sized for the smallest window in the failover chain.
    pub fn prompt_budget(&self) -> usize {
        context::budget(self.config.min_ctx(), self.turn_budget)
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Context window of the primary model (honours `KENNARI_CTX_MAX`).
    pub fn ctx_max(&self) -> usize {
        self.config.ctx_max
    }

    /// Stream one assistant turn, failing over across the model chain as needed.
    pub async fn stream_turn(
        &self,
        session_id: &str,
        messages: &[Value],
        tools: &Value,
        events: &UnboundedSender<DaemonEvent>,
        cancel: &CancellationToken,
    ) -> Result<AssistantTurn> {
        let chain = self.config.model_chain();
        let mut last_err: Option<anyhow::Error> = None;
        let deadline = tokio::time::Instant::now() + self.turn_timeout;

        for (idx, model) in chain.iter().enumerate() {
            let url = format!("{}/chat/completions", self.config.base_url.trim_end_matches('/'));
            let mut body = json!({
                "model": model,
                "messages": messages,
                "tools": tools,
                "tool_choice": "auto",
                "stream": true,
                "usage": { "include": true },
            });
            let rest = &chain[idx + 1..];
            if !rest.is_empty() {
                body["models"] = json!(rest);
            }

            let mut req = self.http.post(&url).json(&body);
            if !self.config.api_key.is_empty() {
                req = req.bearer_auth(&self.config.api_key);
            }

            // Every await below races the cancel token so Esc never waits on the network.
            let sent = tokio::select! {
                _ = cancel.cancelled() => return Err(Cancelled.into()),
                r = tokio::time::timeout_at(watch_until(self.idle, deadline), req.send()) => r,
            };
            let res = match sent {
                Ok(Ok(r)) => r,
                // No response headers within the idle window: fail over like a transport error.
                Err(_) => {
                    let e = self.expired(deadline);
                    if e.downcast_ref::<TurnTimedOut>().is_some() {
                        return Err(e);
                    }
                    last_err = Some(e);
                    if idx + 1 < chain.len() {
                        let _ = events.send(DaemonEvent::FallbackNotice {
                            session_id: session_id.to_string(),
                            from_model: model.clone(),
                            to_model: chain[idx + 1].clone(),
                            reason: "stream stalled".into(),
                        });
                        continue;
                    }
                    break;
                }
                Ok(Err(e)) => {
                    last_err = Some(anyhow::Error::new(e).context("Failed to reach OpenRouter"));
                    if idx + 1 < chain.len() {
                        let _ = events.send(DaemonEvent::FallbackNotice {
                            session_id: session_id.to_string(),
                            from_model: model.clone(),
                            to_model: chain[idx + 1].clone(),
                            reason: "transport error".into(),
                        });
                        continue;
                    }
                    break;
                }
            };

            let status = res.status();
            if !status.is_success() {
                if should_failover(status.as_u16()) && idx + 1 < chain.len() {
                    let _ = events.send(DaemonEvent::FallbackNotice {
                        session_id: session_id.to_string(),
                        from_model: model.clone(),
                        to_model: chain[idx + 1].clone(),
                        reason: format!("HTTP {}", status.as_u16()),
                    });
                    last_err = Some(anyhow::anyhow!("HTTP {}", status.as_u16()));
                    continue;
                }
                let text = tokio::select! {
                    _ = cancel.cancelled() => return Err(Cancelled.into()),
                    t = tokio::time::timeout_at(deadline, res.text()) => match t {
                        Ok(t) => t.unwrap_or_default(),
                        Err(_) => return Err(self.expired(deadline)),
                    },
                };
                anyhow::bail!("OpenRouter error ({}): {}", status, text);
            }

            let started = std::time::Instant::now();
            let turn = match self.consume_stream(session_id, res, events, cancel, deadline).await {
                Ok(t) => t,
                // Stalled mid-stream: try the next model (partial text already shown stays shown).
                Err(e) if e.downcast_ref::<StreamStalled>().is_some() && idx + 1 < chain.len() => {
                    let _ = events.send(DaemonEvent::FallbackNotice {
                        session_id: session_id.to_string(),
                        from_model: model.clone(),
                        to_model: chain[idx + 1].clone(),
                        reason: "stream stalled".into(),
                    });
                    last_err = Some(e);
                    continue;
                }
                Err(e) => return Err(e),
            };
            let _ = events.send(DaemonEvent::UsageUpdate {
                session_id: session_id.to_string(),
                used: turn.used_tokens,
                max: self.config.ctx_for(model),
            });
            let _ = events.send(DaemonEvent::UsageDetail {
                session_id: session_id.to_string(),
                prompt_tokens: turn.prompt_tokens,
                completion_tokens: turn.completion_tokens,
                reasoning_tokens: turn.reasoning_tokens,
                elapsed_ms: started.elapsed().as_millis() as u64,
            });
            return Ok(turn);
        }

        Err(last_err.unwrap_or_else(|| anyhow::anyhow!("no models available")))
    }

    /// Drain an SSE body into an `AssistantTurn`, emitting deltas as they arrive.
    async fn consume_stream(
        &self,
        session_id: &str,
        res: reqwest::Response,
        events: &UnboundedSender<DaemonEvent>,
        cancel: &CancellationToken,
        deadline: tokio::time::Instant,
    ) -> Result<AssistantTurn> {
        let mut turn = AssistantTurn::default();
        let mut splitter = ThinkSplitter::default();
        let mut tool_calls: Vec<ToolCall> = Vec::new();
        let mut usage = UsageCounts::default();
        let mut buf = String::new();
        let mut stream = res.bytes_stream();
        // Only real deltas move this; keep-alive comments and blank lines do not.
        let mut last_progress = tokio::time::Instant::now();

        loop {
            let wake = watch_until(self.idle, deadline).min(last_progress + self.idle);
            let chunk = tokio::select! {
                _ = cancel.cancelled() => return Err(Cancelled.into()),
                next = tokio::time::timeout_at(wake, stream.next()) => match next {
                    Ok(n) => n,
                    Err(_) => return Err(self.expired(deadline)),
                },
            };
            let Some(chunk) = chunk else { break };
            let bytes = chunk.context("stream read error")?;
            buf.push_str(&String::from_utf8_lossy(&bytes));

            // SSE events are newline-delimited; process every complete line.
            let mut done = false;
            while let Some(nl) = buf.find('\n') {
                let line: String = buf.drain(..=nl).collect();
                let line = line.trim();
                let Some(data) = line.strip_prefix("data:") else {
                    continue;
                };
                let data = data.trim();
                if data == "[DONE]" {
                    // End of the response: stop reading even if the provider keeps the
                    // connection open (it may keep sending keep-alives after `[DONE]`).
                    buf.clear();
                    done = true;
                    break;
                }
                if data.is_empty() {
                    continue;
                }
                let chunk: Value = match serde_json::from_str(data) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                // OpenRouter emits a final chunk carrying token usage when requested.
                let mut progressed = false;
                if let Some(u) = extract_usage_detail(&chunk) {
                    usage = u;
                    progressed = true;
                }
                progressed |= apply_delta(&chunk, session_id, events, &mut splitter, &mut turn, &mut tool_calls);
                if progressed {
                    last_progress = tokio::time::Instant::now();
                }
            }
            if done {
                break;
            }
        }

        // Flush any buffered content and partial think-tag state.
        let (think, answer) = splitter.finish();
        if !think.is_empty() {
            turn.reasoning.push_str(&think);
            let _ = events.send(DaemonEvent::ThinkingDelta {
                session_id: session_id.to_string(),
                text: think,
            });
        }
        if !answer.is_empty() {
            turn.content.push_str(&answer);
            let _ = events.send(DaemonEvent::AssistantDelta {
                session_id: session_id.to_string(),
                text: answer,
            });
        }
        turn.tool_calls = tool_calls;
        turn.used_tokens = usage.total;
        turn.prompt_tokens = usage.prompt;
        turn.completion_tokens = usage.completion;
        turn.reasoning_tokens = usage.reasoning;
        Ok(turn)
    }
}

/// The next watchdog wake-up for a fresh wait: `idle` from now, capped at the wall-clock deadline.
fn watch_until(idle: std::time::Duration, deadline: tokio::time::Instant) -> tokio::time::Instant {
    (tokio::time::Instant::now() + idle).min(deadline)
}

/// Token usage reported in a final SSE chunk.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct UsageCounts {
    total: usize,
    prompt: usize,
    completion: usize,
    reasoning: usize,
}

/// Extract the full usage breakdown from an SSE chunk, if present.
fn extract_usage_detail(chunk: &Value) -> Option<UsageCounts> {
    let total = extract_usage(chunk)?;
    let u = chunk.get("usage")?;
    let n = |v: Option<&Value>| v.and_then(|x| x.as_u64()).unwrap_or(0) as usize;
    Some(UsageCounts {
        total,
        prompt: n(u.get("prompt_tokens")),
        completion: n(u.get("completion_tokens")),
        reasoning: n(u.get("completion_tokens_details").and_then(|d| d.get("reasoning_tokens"))),
    })
}

/// Extract total token usage from an SSE chunk, if present.
fn extract_usage(chunk: &Value) -> Option<usize> {
    let u = chunk.get("usage")?;
    let t = u
        .get("total_tokens")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            let p = u.get("prompt_tokens")?.as_u64()?;
            let c = u.get("completion_tokens")?.as_u64()?;
            Some(p + c)
        })?;
    (t > 0).then_some(t as usize)
}

/// Apply one parsed SSE chunk to the running turn and emit its deltas. Returns whether the chunk
/// carried any progress (content, reasoning, or tool-call data) for the idle watchdog.
fn apply_delta(
    chunk: &Value,
    session_id: &str,
    events: &UnboundedSender<DaemonEvent>,
    splitter: &mut ThinkSplitter,
    turn: &mut AssistantTurn,
    tool_calls: &mut Vec<ToolCall>,
) -> bool {
    let delta = &chunk["choices"][0]["delta"];
    let mut progressed = false;

    // Explicit reasoning fields stream straight out as ThinkingDelta.
    for key in ["reasoning_content", "reasoning"] {
        if let Some(text) = delta[key].as_str() {
            if !text.is_empty() {
                progressed = true;
                turn.reasoning.push_str(text);
                let _ = events.send(DaemonEvent::ThinkingDelta {
                    session_id: session_id.to_string(),
                    text: text.to_string(),
                });
            }
        }
    }

    if let Some(text) = delta["content"].as_str() {
        if !text.is_empty() {
            progressed = true;
            let (think, answer) = splitter.feed(text);
            if !think.is_empty() {
                turn.reasoning.push_str(&think);
                let _ = events.send(DaemonEvent::ThinkingDelta {
                    session_id: session_id.to_string(),
                    text: think,
                });
            }
            if !answer.is_empty() {
                turn.content.push_str(&answer);
                let _ = events.send(DaemonEvent::AssistantDelta {
                    session_id: session_id.to_string(),
                    text: answer,
                });
            }
        }
    }

    if let Some(calls) = delta["tool_calls"].as_array() {
        progressed |= !calls.is_empty();
        for call in calls {
            let idx = call["index"].as_u64().unwrap_or(tool_calls.len() as u64) as usize;
            while tool_calls.len() <= idx {
                tool_calls.push(ToolCall::default());
            }
            let slot = &mut tool_calls[idx];
            if let Some(id) = call["id"].as_str() {
                slot.id = id.to_string();
            }
            if let Some(name) = call["function"]["name"].as_str() {
                slot.name.push_str(name);
            }
            if let Some(args) = call["function"]["arguments"].as_str() {
                slot.arguments.push_str(args);
            }
        }
    }
    progressed
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn failover_statuses() {
        assert!(should_failover(429));
        assert!(should_failover(500));
        assert!(should_failover(502));
        assert!(should_failover(503));
        assert!(should_failover(504));
        assert!(!should_failover(200));
        assert!(!should_failover(400));
        assert!(!should_failover(401));
    }

    #[test]
    fn think_splitter_holds_partial_tags() {
        let mut s = ThinkSplitter::default();
        let (t, a) = s.feed("hello <thi");
        assert_eq!(t, "");
        assert_eq!(a, "hello ");
        let (t, a) = s.feed("nk>deep thought</thi");
        assert_eq!(t, "deep thought");
        assert_eq!(a, "");
        let (t, a) = s.feed("nk>answer");
        assert_eq!(t, "");
        assert_eq!(a, "answer");
        let (t, a) = s.finish();
        assert!(t.is_empty() && a.is_empty());
    }

    #[test]
    fn think_splitter_survives_multibyte_chunk_edges() {
        // Regression: `deepseek-v4.1-flash` output ending a chunk in `—` panicked the turn task
        // ("start byte index 5 is not a char boundary; it is inside '—'").
        let mut s = ThinkSplitter::default();
        let mut answer = String::new();
        let mut thinking = String::new();
        for chunk in ["abcd—", "—", "x—<thi", "nk>深い—考え</thi", "nk>…done — ", "é"] {
            let (t, a) = s.feed(chunk);
            thinking.push_str(&t);
            answer.push_str(&a);
        }
        let (t, a) = s.finish();
        thinking.push_str(&t);
        answer.push_str(&a);
        assert_eq!(thinking, "深い—考え");
        assert_eq!(answer, "abcd——x—…done — é");
        for tag in [THINK_OPEN, THINK_CLOSE] {
            assert_eq!(held_suffix("—", tag), 0);
            assert_eq!(held_suffix("ab—<", tag), 1);
        }
    }

    #[test]
    fn apply_delta_accumulates_content_and_tool_calls() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut splitter = ThinkSplitter::default();
        let mut turn = AssistantTurn::default();
        let mut calls: Vec<ToolCall> = Vec::new();

        let c1 = json!({"choices":[{"delta":{"content":"hi","reasoning_content":"think"}}]});
        apply_delta(&c1, "s", &tx, &mut splitter, &mut turn, &mut calls);
        let c2 = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"read_file","arguments":"{\"path\""}}]}}]});
        apply_delta(&c2, "s", &tx, &mut splitter, &mut turn, &mut calls);
        let c3 = json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":":\"a.rs\"}"}}]}}]});
        apply_delta(&c3, "s", &tx, &mut splitter, &mut turn, &mut calls);

        assert_eq!(turn.content, "hi");
        assert_eq!(turn.reasoning, "think");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "call_1");
        assert_eq!(calls[0].name, "read_file");
        assert_eq!(calls[0].arguments, "{\"path\":\"a.rs\"}");

        let mut seen = 0;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                DaemonEvent::ThinkingDelta { text, .. } => assert_eq!(text, "think"),
                DaemonEvent::AssistantDelta { text, .. } => assert_eq!(text, "hi"),
                _ => {}
            }
            seen += 1;
        }
        assert_eq!(seen, 2);
    }

    #[test]
    fn extracts_usage_from_final_chunk() {
        assert_eq!(extract_usage(&json!({"usage":{"total_tokens":1234}})), Some(1234));
        assert_eq!(
            extract_usage(&json!({"usage":{"prompt_tokens":100,"completion_tokens":50}})),
            Some(150)
        );
        assert_eq!(extract_usage(&json!({"usage":{"total_tokens":0}})), None);
        assert_eq!(extract_usage(&json!({"choices":[{"delta":{}}]})), None);
    }

    // ---- cancellation against a stalled mock server -------------------------------------------

    use crate::config::{Config, DEFAULT_CTX_MAX};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn mock_cfg(addr: std::net::SocketAddr) -> Config {
        Config {
            api_key: String::new(),
            base_url: format!("http://{}", addr),
            model: "m/primary".into(),
            fallback_providers: Vec::new(),
            ctx_max: DEFAULT_CTX_MAX,
        }
    }

    /// Accept one connection, read the request head, then either stall silently (`headers=false`)
    /// or send SSE headers + one data chunk and stall mid-stream (`headers=true`).
    async fn stalled_server(headers: bool) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut sock, _) = l.accept().await.unwrap();
            let mut buf = [0u8; 8192];
            let _ = sock.read(&mut buf).await;
            if headers {
                let body = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n{:x}\r\n{}\r\n",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            }
            tokio::time::sleep(Duration::from_secs(60)).await; // stall
        });
        addr
    }

    async fn cancel_after_100ms(headers: bool) -> (anyhow::Result<AssistantTurn>, Duration) {
        let addr = stalled_server(headers).await;
        let client = LlmClient::new(mock_cfg(addr));
        let (tx, _rx) = mpsc::unbounded_channel();
        let token = CancellationToken::new();
        let t2 = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            t2.cancel();
        });
        let started = Instant::now();
        let r = client.stream_turn("s", &[json!({"role":"user","content":"x"})], &json!([]), &tx, &token).await;
        (r, started.elapsed())
    }

    #[tokio::test]
    async fn cancel_aborts_stalled_sse_stream_in_under_500ms() {
        let (r, took) = cancel_after_100ms(true).await;
        assert!(is_cancelled(&r.unwrap_err()));
        assert!(took < Duration::from_millis(500), "cancel took {:?}", took);
    }

    #[tokio::test]
    async fn cancel_aborts_request_that_never_responds_in_under_500ms() {
        let (r, took) = cancel_after_100ms(false).await;
        assert!(is_cancelled(&r.unwrap_err()));
        assert!(took < Duration::from_millis(500), "cancel took {:?}", took);
    }

    #[test]
    fn usage_detail_reads_prompt_completion_and_reasoning() {
        let c = json!({"usage":{"prompt_tokens":100,"completion_tokens":50,"total_tokens":150,
            "completion_tokens_details":{"reasoning_tokens":20}}});
        assert_eq!(
            extract_usage_detail(&c),
            Some(UsageCounts { total: 150, prompt: 100, completion: 50, reasoning: 20 })
        );
    }

    // ---- idle / stall timeout ----------------------------------------------------------------

    fn sse_ok(text: &str) -> String {
        let body = format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{}\"}}}}]}}\n\ndata: [DONE]\n\n",
            text
        );
        format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}", body)
    }

    /// First connection stalls (`first_stall`: after one delta, or with no response at all);
    /// every later connection answers `ok`.
    async fn flaky_server(first_stall: &'static str) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            let mut n = 0;
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                n += 1;
                let first = n == 1;
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    if first && first_stall == "silent" {
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    } else if first {
                        let head = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"par\"}}]}\n\n";
                        let _ = sock.write_all(head.as_bytes()).await;
                        tokio::time::sleep(Duration::from_secs(60)).await;
                    } else {
                        let _ = sock.write_all(sse_ok("recovered").as_bytes()).await;
                        let _ = sock.shutdown().await;
                    }
                });
            }
        });
        addr
    }

    fn two_model_cfg(addr: std::net::SocketAddr) -> Config {
        let mut c = mock_cfg(addr);
        c.fallback_providers = vec![crate::config::FallbackProvider {
            provider: "openrouter".into(),
            model: "m/fallback".into(),
            base_url: c.base_url.clone(),
        }];
        c
    }

    #[test]
    fn stream_timeout_default_is_60s() {
        // (no env mutation: the pure default is what ships)
        assert_eq!(DEFAULT_STREAM_TIMEOUT, Duration::from_secs(60));
        assert!(stream_timeout_from_env() >= Duration::from_secs(1));
    }

    #[tokio::test]
    async fn stalled_stream_fails_over_to_the_next_model() {
        for mode in ["mid-stream", "silent"] {
            let addr = flaky_server(mode).await;
            let client = LlmClient::new(two_model_cfg(addr)).with_stream_timeout(Duration::from_millis(300));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let token = CancellationToken::new();
            let started = Instant::now();
            let turn = client
                .stream_turn("s", &[json!({"role":"user","content":"x"})], &json!([]), &tx, &token)
                .await
                .unwrap_or_else(|e| panic!("{}: {}", mode, e));
            assert!(started.elapsed() < Duration::from_secs(3), "{} took {:?}", mode, started.elapsed());
            assert!(turn.content.ends_with("recovered"), "{}: {:?}", mode, turn.content);
            let mut notice = None;
            while let Ok(ev) = rx.try_recv() {
                if let DaemonEvent::FallbackNotice { to_model, reason, .. } = ev {
                    notice = Some((to_model, reason));
                }
            }
            assert_eq!(notice, Some(("m/fallback".to_string(), "stream stalled".to_string())), "{}", mode);
        }
    }

    #[tokio::test]
    async fn stalled_stream_without_fallback_is_a_clean_timeout_error() {
        let addr = stalled_server(true).await;
        let client = LlmClient::new(mock_cfg(addr)).with_stream_timeout(Duration::from_millis(300));
        let (tx, _rx) = mpsc::unbounded_channel();
        let token = CancellationToken::new();
        let started = Instant::now();
        let err = client
            .stream_turn("s", &[json!({"role":"user","content":"x"})], &json!([]), &tx, &token)
            .await
            .unwrap_err();
        assert!(err.downcast_ref::<StreamStalled>().is_some(), "{}", err);
        assert!(err.to_string().contains("stream stalled"), "{}", err);
        assert!(!is_cancelled(&err));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    // ---- progress watchdog / wall-clock turn timeout ------------------------------------------

    /// Answer every connection with SSE headers + `prelude`, then write `tick` every 50ms forever
    /// without closing (a provider that keeps the socket alive).
    async fn ticking_server(prelude: &'static str, tick: &'static str) -> std::net::SocketAddr {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = l.accept().await else { return };
                tokio::spawn(async move {
                    let mut buf = [0u8; 8192];
                    let _ = sock.read(&mut buf).await;
                    let head = format!("HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\n{}", prelude);
                    if sock.write_all(head.as_bytes()).await.is_err() {
                        return;
                    }
                    loop {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        if sock.write_all(tick.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        addr
    }

    const KEEPALIVE: &str = ": OPENROUTER PROCESSING\n\n";
    const DELTA_HI: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    const REASONING_TICK: &str = "data: {\"choices\":[{\"delta\":{\"reasoning\":\"hmm \"}}]}\n\n";

    async fn run_once(client: &LlmClient) -> (anyhow::Result<AssistantTurn>, Duration, Vec<DaemonEvent>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let token = CancellationToken::new();
        let started = Instant::now();
        let r = tokio::time::timeout(
            Duration::from_secs(10),
            client.stream_turn("s", &[json!({"role":"user","content":"x"})], &json!([]), &tx, &token),
        )
        .await
        .expect("stream_turn hung: watchdog never fired");
        let mut evs = Vec::new();
        while let Ok(e) = rx.try_recv() {
            evs.push(e);
        }
        (r, started.elapsed(), evs)
    }

    #[test]
    fn timeout_env_parsing_and_defaults() {
        assert_eq!(DEFAULT_TURN_TIMEOUT, Duration::from_secs(180));
        assert_eq!(secs_or(Some(" 42 ".into()), DEFAULT_TURN_TIMEOUT), Duration::from_secs(42));
        assert_eq!(secs_or(Some("0".into()), DEFAULT_TURN_TIMEOUT), DEFAULT_TURN_TIMEOUT);
        assert_eq!(secs_or(Some("-5".into()), DEFAULT_TURN_TIMEOUT), DEFAULT_TURN_TIMEOUT);
        assert_eq!(secs_or(Some("soon".into()), DEFAULT_TURN_TIMEOUT), DEFAULT_TURN_TIMEOUT);
        assert_eq!(secs_or(None, DEFAULT_STREAM_TIMEOUT), DEFAULT_STREAM_TIMEOUT);
        assert!(turn_timeout_from_env() >= Duration::from_secs(1));
    }

    #[test]
    fn keepalive_and_empty_chunks_are_not_progress() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut sp = ThinkSplitter::default();
        let mut turn = AssistantTurn::default();
        let mut calls = Vec::new();
        let mut f = |c: Value| apply_delta(&c, "s", &tx, &mut sp, &mut turn, &mut calls);
        assert!(!f(json!({"choices":[{"delta":{}}]})));
        assert!(!f(json!({"choices":[{"delta":{"content":""}}]})));
        assert!(!f(json!({"choices":[{"delta":{"role":"assistant"},"finish_reason":null}]})));
        assert!(f(json!({"choices":[{"delta":{"reasoning":"r"}}]})));
        assert!(f(json!({"choices":[{"delta":{"content":"c"}}]})));
        assert!(f(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{"}}]}}]})));
    }

    #[tokio::test]
    async fn keepalive_comments_do_not_reset_the_idle_watchdog() {
        // The 27-minute `thinking` hang: one delta, then only SSE keep-alive comments forever.
        let addr = ticking_server(DELTA_HI, KEEPALIVE).await;
        let client = LlmClient::new(mock_cfg(addr))
            .with_stream_timeout(Duration::from_millis(300))
            .with_turn_timeout(Duration::from_secs(30));
        let (r, took, _) = run_once(&client).await;
        let err = r.unwrap_err();
        assert!(err.downcast_ref::<StreamStalled>().is_some(), "{err}");
        assert!(took < Duration::from_secs(2), "took {took:?}");
    }

    #[tokio::test]
    async fn done_ends_the_response_even_if_the_socket_stays_open() {
        // Drafted output + `[DONE]`, but the provider never closes the connection.
        let prelude = "data: {\"choices\":[{\"delta\":{\"content\":\"final answer\"}}]}\n\ndata: [DONE]\n\n";
        let addr = ticking_server(prelude, KEEPALIVE).await;
        let client = LlmClient::new(mock_cfg(addr)).with_stream_timeout(Duration::from_secs(30));
        let (r, took, _) = run_once(&client).await;
        let turn = r.expect("[DONE] must complete the turn");
        assert_eq!(turn.content, "final answer");
        assert!(took < Duration::from_secs(2), "took {took:?}");
    }

    #[tokio::test]
    async fn endless_reasoning_hits_the_wall_clock_turn_timeout_without_failover() {
        // Reasoning deltas keep arriving (the idle watchdog is satisfied) but never finish.
        let addr = ticking_server(REASONING_TICK, REASONING_TICK).await;
        let client = LlmClient::new(two_model_cfg(addr))
            .with_stream_timeout(Duration::from_secs(30))
            .with_turn_timeout(Duration::from_millis(500));
        let (r, took, evs) = run_once(&client).await;
        let err = r.unwrap_err();
        assert!(err.downcast_ref::<TurnTimedOut>().is_some(), "{err}");
        assert!(err.to_string().contains("turn timed out"), "{err}");
        assert!(!is_cancelled(&err));
        assert!(took >= Duration::from_millis(450) && took < Duration::from_secs(2), "took {took:?}");
        assert!(evs.iter().any(|e| matches!(e, DaemonEvent::ThinkingDelta { .. })));
        assert!(
            !evs.iter().any(|e| matches!(e, DaemonEvent::FallbackNotice { .. })),
            "a wall-clock timeout is terminal, not a failover"
        );
    }

    #[tokio::test]
    async fn wall_clock_also_bounds_a_request_that_never_responds() {
        let addr = stalled_server(false).await;
        let client = LlmClient::new(mock_cfg(addr))
            .with_stream_timeout(Duration::from_secs(30))
            .with_turn_timeout(Duration::from_millis(400));
        let (r, took, _) = run_once(&client).await;
        assert!(r.unwrap_err().downcast_ref::<TurnTimedOut>().is_some());
        assert!(took < Duration::from_secs(2), "took {took:?}");
    }
}
