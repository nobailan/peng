//! Token and cost accounting.
//!
//! The arena scores `cost per pass`, `pass rate`, `cache hit rate` and
//! `time per pass`. Three of those four are token bookkeeping, so this module
//! is not decoration: it is the instrument panel we optimise against.

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub prompt_tokens: u64,
    pub cache_hit_tokens: u64,
    pub cache_miss_tokens: u64,
    pub completion_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, other: &Usage) {
        self.prompt_tokens += other.prompt_tokens;
        self.cache_hit_tokens += other.cache_hit_tokens;
        self.cache_miss_tokens += other.cache_miss_tokens;
        self.completion_tokens += other.completion_tokens;
    }

    pub fn cache_hit_rate(&self) -> f64 {
        if self.prompt_tokens == 0 {
            0.0
        } else {
            self.cache_hit_tokens as f64 / self.prompt_tokens as f64
        }
    }

    /// Uncached input tokens. This is the number that actually scales cost when
    /// the cache is hot, so it is tracked separately rather than inferred.
    pub fn uncached(&self) -> u64 {
        if self.cache_miss_tokens > 0 {
            self.cache_miss_tokens
        } else {
            self.prompt_tokens.saturating_sub(self.cache_hit_tokens)
        }
    }

    pub fn cost_usd(&self, cfg: &crate::config::Config) -> f64 {
        let hit = self.cache_hit_tokens as f64;
        let miss = if self.cache_miss_tokens > 0 {
            self.cache_miss_tokens as f64
        } else {
            (self.prompt_tokens as f64 - hit).max(0.0)
        };
        (miss * cfg.price_input
            + hit * cfg.price_cached
            + self.completion_tokens as f64 * cfg.price_output)
            / 1_000_000.0
    }

    pub fn report(&self, cfg: &crate::config::Config, turns: u32, elapsed_s: f64) -> String {
        let cost = self.cost_usd(cfg);
        format!(
            "turns={turns} prompt={p} (hit={h} {rate:.1}% miss={m}) completion={c} cost=${cost:.4} elapsed={e:.1}s",
            turns = turns,
            p = self.prompt_tokens,
            h = self.cache_hit_tokens,
            rate = self.cache_hit_rate() * 100.0,
            m = self.prompt_tokens.saturating_sub(self.cache_hit_tokens),
            c = self.completion_tokens,
            cost = cost,
            e = elapsed_s,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_uses_discounted_cache_rate() {
        let cfg = crate::config::Config {
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            max_turns: 0,
            max_output_tokens: 0,
            tool_output_max_bytes: 0,
            tool_output_max_lines: 0,
            context_budget_tokens: 0,
            price_input: 1.0,
            price_cached: 0.1,
            price_output: 2.0,
            quiet: true,
        };
        let u = Usage {
            prompt_tokens: 1_000_000,
            cache_hit_tokens: 900_000,
            cache_miss_tokens: 100_000,
            completion_tokens: 1_000_000,
        };
        // 0.1M*1.0 + 0.9M*0.1 + 1.0M*2.0
        assert!((u.cost_usd(&cfg) - (0.1 + 0.09 + 2.0)).abs() < 1e-9);
        assert!((u.cache_hit_rate() - 0.9).abs() < 1e-9);
    }
}
