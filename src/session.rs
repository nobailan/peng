//! Conversation state and the two things that actually control cost:
//! tool-output truncation and the context budget.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

use crate::config::Config;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::System => "system",
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::Tool => "tool",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

#[derive(Clone, Debug)]
pub struct Message {
    pub role: Role,
    pub content: Option<String>,
    pub tool_calls: Vec<ToolCall>,
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: Some(text.into()),
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: Some(text.into()),
            tool_calls: vec![],
            tool_call_id: None,
        }
    }
    pub fn assistant(text: Option<String>, tool_calls: Vec<ToolCall>) -> Self {
        Self {
            role: Role::Assistant,
            content: text,
            tool_calls,
            tool_call_id: None,
        }
    }
    pub fn tool_result(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            role: Role::Tool,
            content: Some(text.into()),
            tool_calls: vec![],
            tool_call_id: Some(id.into()),
        }
    }

    /// Serialise to the OpenAI chat-completions wire shape.
    ///
    /// Deliberately omits reasoning content: providers either reject it on the
    /// way back or ignore it, and it is pure token waste in the prefix.
    pub fn to_wire(&self) -> Value {
        match self.role {
            Role::Tool => json!({
                "role": "tool",
                "tool_call_id": self.tool_call_id.clone().unwrap_or_default(),
                "content": self.content.clone().unwrap_or_default(),
            }),
            Role::Assistant if !self.tool_calls.is_empty() => json!({
                "role": "assistant",
                "content": self.content.clone().map(Value::String).unwrap_or(Value::Null),
                "tool_calls": self.tool_calls.iter().map(|c| json!({
                    "id": c.id,
                    "type": "function",
                    "function": { "name": c.name, "arguments": c.arguments },
                })).collect::<Vec<_>>(),
            }),
            _ => json!({
                "role": self.role.as_str(),
                "content": self.content.clone().unwrap_or_default(),
            }),
        }
    }
}

/// Rough token estimate. Deliberately cheap: 4 ASCII chars or 1.5 CJK chars per
/// token, whichever the byte class suggests. Only used for the budget guard.
pub fn estimate_tokens(text: &str) -> u64 {
    let mut ascii = 0u64;
    let mut non_ascii = 0u64;
    for b in text.bytes() {
        if b.is_ascii() {
            ascii += 1;
        } else {
            non_ascii += 1;
        }
    }
    (ascii / 4) + (non_ascii / 2)
}

pub fn conversation_tokens(msgs: &[Message]) -> u64 {
    msgs.iter()
        .map(|m| {
            let c = m.content.as_deref().unwrap_or("");
            estimate_tokens(c)
                + m.tool_calls
                    .iter()
                    .map(|t| estimate_tokens(&t.arguments) + 8)
                    .sum::<u64>()
        })
        .sum()
}

/// Truncate a tool result, spilling the full text to disk.
///
/// Head-and-tail: the first lines usually carry the command echo and the first
/// error, the last lines carry the summary. The middle is what we can afford to
/// lose, and the spill file lets the model go get it if it disagrees.
pub fn truncate_output(cfg: &Config, spill_dir: &Path, label: &str, text: &str) -> String {
    let bytes = text.len();
    let lines = text.lines().count();
    if bytes <= cfg.tool_output_max_bytes && lines <= cfg.tool_output_max_lines {
        return text.to_string();
    }

    let mut out = String::new();
    let keep_lines = cfg.tool_output_max_lines.min(lines);
    let head_n = keep_lines / 2;
    let tail_n = keep_lines / 2;

    let all: Vec<&str> = text.lines().collect();
    for line in all.iter().take(head_n) {
        out.push_str(line);
        out.push('\n');
    }
    let elided = lines.saturating_sub(head_n + tail_n);
    out.push_str(&format!(
        "\n... [{elided} lines / {} bytes elided: over {} bytes or {} lines] ...\n",
        bytes.saturating_sub(out.len()),
        cfg.tool_output_max_bytes,
        cfg.tool_output_max_lines
    ));
    for line in all.iter().skip(lines - tail_n) {
        out.push_str(line);
        out.push('\n');
    }

    if let Some(path) = spill(spill_dir, label, text) {
        out.push_str(&format!("\n[full output: {}]\n", path.display()));
    }
    out
}

pub fn spill(dir: &Path, label: &str, text: &str) -> Option<PathBuf> {
    std::fs::create_dir_all(dir).ok()?;
    let safe: String = label
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(48)
        .collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = dir.join(format!("{safe}-{stamp}.log"));
    std::fs::write(&path, text).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> Config {
        Config {
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            max_turns: 0,
            max_output_tokens: 0,
            tool_output_max_bytes: 100,
            tool_output_max_lines: 10,
            context_budget_tokens: 0,
            price_input: 0.0,
            price_cached: 0.0,
            price_output: 0.0,
            quiet: true,
        }
    }

    #[test]
    fn short_output_passes_through_untouched() {
        let got = truncate_output(&cfg(), Path::new("target/test-spill"), "t", "a\nb\n");
        assert_eq!(got, "a\nb\n");
    }

    #[test]
    fn long_output_is_head_tail_truncated_and_spilled() {
        let text: String = (0..500).map(|i| format!("line {i}\n")).collect();
        let got = truncate_output(&cfg(), Path::new("target/test-spill"), "big", &text);
        assert!(got.len() < text.len());
        assert!(got.contains("line 0"));
        assert!(got.contains("line 499"));
        assert!(got.contains("elided"));
        assert!(got.contains("full output:"));
        assert!(!got.contains("line 250"));
    }

    #[test]
    fn wire_shape_for_assistant_tool_calls() {
        let m = Message::assistant(
            None,
            vec![ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: "{}".into(),
            }],
        );
        let w = m.to_wire();
        assert_eq!(w["role"], "assistant");
        assert_eq!(w["tool_calls"][0]["function"]["name"], "bash");
    }

    #[test]
    fn estimates_cjk_more_densely_than_ascii() {
        assert!(estimate_tokens("你好世界") > estimate_tokens("hello wor"));
    }
}
