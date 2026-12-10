//! Runtime configuration, entirely from the environment.

use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub max_turns: u32,
    pub max_output_tokens: u32,
    /// Per-tool-output cap before spilling to disk.
    pub tool_output_max_bytes: usize,
    /// Per-tool-output line cap.
    pub tool_output_max_lines: usize,
    /// Hard ceiling on the whole request. Truncation normally keeps us far below.
    pub context_budget_tokens: u64,
    /// Price in USD per million tokens, used only for the printed estimate.
    pub price_input: f64,
    pub price_cached: f64,
    pub price_output: f64,
    pub quiet: bool,
}

fn var(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.trim().is_empty())
}

fn first(keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| var(k))
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let api_key = first(&["PENG_API_KEY", "DEEPSEEK_API_KEY", "OPENAI_API_KEY"])
            .ok_or("no API key: set PENG_API_KEY (or DEEPSEEK_API_KEY / OPENAI_API_KEY)")?;

        Ok(Self {
            base_url: first(&["PENG_BASE_URL", "OPENAI_BASE_URL"])
                .unwrap_or_else(|| "https://api.deepseek.com".to_string())
                .trim_end_matches('/')
                .to_string(),
            api_key,
            model: first(&["PENG_MODEL"]).unwrap_or_else(|| "deepseek-v4.1-flash".to_string()),
            max_turns: var("PENG_MAX_TURNS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(60),
            max_output_tokens: var("PENG_MAX_OUTPUT_TOKENS")
                .and_then(|v| v.parse().ok())
                .unwrap_or(32_768),
            tool_output_max_bytes: var("PENG_TOOL_MAX_BYTES")
                .and_then(|v| v.parse().ok())
                .unwrap_or(50 * 1024),
            tool_output_max_lines: var("PENG_TOOL_MAX_LINES")
                .and_then(|v| v.parse().ok())
                .unwrap_or(2_000),
            context_budget_tokens: var("PENG_CONTEXT_BUDGET")
                .and_then(|v| v.parse().ok())
                .unwrap_or(96_000),
            price_input: f64_var("PENG_PRICE_INPUT", 0.28),
            price_cached: f64_var("PENG_PRICE_CACHED", 0.028),
            price_output: f64_var("PENG_PRICE_OUTPUT", 0.42),
            quiet: var("PENG_QUIET").is_some(),
        })
    }

    pub fn chat_url(&self) -> String {
        format!("{}/v1/chat/completions", self.base_url)
    }
}

fn f64_var(key: &str, default: f64) -> f64 {
    var(key).and_then(|v| v.parse().ok()).unwrap_or(default)
}
