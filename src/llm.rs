//! OpenAI-compatible streaming client.
//!
//! Written against the blocking `ureq` API on purpose: the agent loop is I/O
//! bound, so an async runtime would add a scheduler and a dependency graph
//! without adding throughput. One request, one thread, one SSE reader.

use serde_json::{json, Map, Value};
use std::io::{BufRead, BufReader};
use std::time::Duration;

use crate::config::Config;
use crate::session::{Message, ToolCall};
use crate::usage::Usage;

pub struct TurnResult {
    pub text: Option<String>,
    /// Raw reasoning text. Kept for logging only; never sent back to the model.
    pub reasoning: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub usage: Usage,
    pub finish_reason: Option<String>,
}

pub struct LlmClient {
    cfg: Config,
}

impl LlmClient {
    pub fn new(cfg: Config) -> Self {
        Self { cfg }
    }

    pub fn chat(
        &self,
        messages: &[Message],
        tools: &[Value],
        on_text: &mut dyn FnMut(&str),
        on_reasoning: &mut dyn FnMut(&str),
    ) -> Result<TurnResult, String> {
        let body = self.build_body(messages, tools);
        let resp = self.send_with_retry(&body)?;
        self.consume_stream(resp, on_text, on_reasoning)
    }

    fn build_body(&self, messages: &[Message], tools: &[Value]) -> Value {
        let mut body = Map::new();
        body.insert("model".into(), json!(self.cfg.model));
        body.insert(
            "messages".into(),
            Value::Array(messages.iter().map(|m| m.to_wire()).collect()),
        );
        body.insert("stream".into(), json!(true));
        body.insert("stream_options".into(), json!({ "include_usage": true }));
        body.insert("max_tokens".into(), json!(self.cfg.max_output_tokens));
        if !tools.is_empty() {
            body.insert("tools".into(), Value::Array(tools.to_vec()));
        }
        Value::Object(body)
    }

    fn send_with_retry(&self, body: &Value) -> Result<ureq::Response, String> {
        let mut last = String::new();
        for attempt in 0..4u32 {
            if attempt > 0 {
                let backoff = 250u64 * (1 << (attempt - 1));
                std::thread::sleep(Duration::from_millis(backoff));
            }
            let req = ureq::post(&self.cfg.chat_url())
                .set("Authorization", &format!("Bearer {}", self.cfg.api_key))
                .set("Content-Type", "application/json")
                .set("Accept", "text/event-stream")
                .timeout(Duration::from_secs(1_800));
            match req.send_json(body.clone()) {
                Ok(r) => return Ok(r),
                Err(ureq::Error::Status(code, r)) => {
                    let detail: String = r.into_string().unwrap_or_default();
                    last = format!("HTTP {code}: {}", detail.trim());
                    // Only transient statuses are worth another identical request.
                    if !(code == 429 || (500..=504).contains(&code)) {
                        return Err(last);
                    }
                }
                Err(e) => {
                    last = format!("transport: {e}");
                }
            }
        }
        Err(format!("giving up after retries: {last}"))
    }

    fn consume_stream(
        &self,
        resp: ureq::Response,
        on_text: &mut dyn FnMut(&str),
        on_reasoning: &mut dyn FnMut(&str),
    ) -> Result<TurnResult, String> {
        let reader = BufReader::new(resp.into_reader());
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut calls: Vec<(u32, ToolCall)> = Vec::new();
        let mut usage = Usage::default();
        let mut finish_reason = None;

        for line in reader.lines() {
            let line = line.map_err(|e| format!("stream read: {e}"))?;
            let Some(payload) = line.strip_prefix("data:") else {
                continue;
            };
            let payload = payload.trim();
            if payload.is_empty() {
                continue;
            }
            if payload == "[DONE]" {
                break;
            }
            let Ok(chunk) = serde_json::from_str::<Value>(payload) else {
                continue;
            };

            if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
                usage.prompt_tokens = u.get("prompt_tokens").and_then(Value::as_u64).unwrap_or(0);
                usage.completion_tokens = u
                    .get("completion_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                usage.cache_hit_tokens = u
                    .get("prompt_cache_hit_tokens")
                    .or_else(|| u.get("cache_read_input_tokens"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                usage.cache_miss_tokens = u
                    .get("prompt_cache_miss_tokens")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
            }

            let Some(choice) = chunk.get("choices").and_then(|c| c.get(0)) else {
                continue;
            };

            if let Some(fr) = choice.get("finish_reason").and_then(Value::as_str) {
                finish_reason = Some(fr.to_string());
            }

            let Some(delta) = choice.get("delta") else {
                continue;
            };

            if let Some(r) = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str)
            {
                if !r.is_empty() {
                    reasoning.push_str(r);
                    on_reasoning(r);
                }
            }

            if let Some(c) = delta.get("content").and_then(Value::as_str) {
                if !c.is_empty() {
                    text.push_str(c);
                    on_text(c);
                }
            }

            if let Some(tcs) = delta.get("tool_calls").and_then(Value::as_array) {
                for tc in tcs {
                    let index = tc.get("index").and_then(Value::as_u64).unwrap_or(0) as u32;
                    let pos = match calls.iter().position(|(i, _)| *i == index) {
                        Some(p) => p,
                        None => {
                            calls.push((index, ToolCall::default()));
                            calls.len() - 1
                        }
                    };
                    let slot = &mut calls[pos].1;
                    if let Some(id) = tc.get("id").and_then(Value::as_str) {
                        slot.id = id.to_string();
                    }
                    if let Some(f) = tc.get("function") {
                        if let Some(n) = f.get("name").and_then(Value::as_str) {
                            if !n.is_empty() {
                                slot.name.push_str(n);
                            }
                        }
                        if let Some(a) = f.get("arguments").and_then(Value::as_str) {
                            slot.arguments.push_str(a);
                        }
                    }
                }
            }
        }

        calls.sort_by_key(|(i, _)| *i);
        let tool_calls: Vec<ToolCall> = calls.into_iter().map(|(_, c)| c).collect();

        Ok(TurnResult {
            text: if text.is_empty() { None } else { Some(text) },
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
            usage,
            finish_reason,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            base_url: "https://example.test".into(),
            api_key: "k".into(),
            model: "m".into(),
            max_turns: 1,
            max_output_tokens: 16,
            tool_output_max_bytes: 0,
            tool_output_max_lines: 0,
            context_budget_tokens: 0,
            price_input: 0.0,
            price_cached: 0.0,
            price_output: 0.0,
            quiet: true,
        }
    }

    #[test]
    fn body_has_no_volatile_fields() {
        let c = LlmClient::new(cfg());
        let body = c.build_body(&[Message::system("s")], &[]);
        // Nothing that changes between turns belongs in the prefix.
        assert!(
            body.get("tools").is_none(),
            "empty tool list must be omitted"
        );
        assert_eq!(body["stream"], true);
        assert_eq!(body["stream_options"]["include_usage"], true);
    }
}
