//! The system prompt.
//!
//! Cache discipline is the whole point of this file. DeepSeek caches on the
//! request prefix, so every byte here is re-sent on every turn. Two rules:
//!
//! 1. Nothing volatile. No timestamps, no turn counters, no session ids, no
//!    dynamic tool lists. The date is omitted entirely; a coding task does not
//!    need it and a changing date burns the prefix cache across runs.
//! 2. No tool catalogue. The API already ships tool schemas on every request.
//!    Listing them again in prose doubles that cost for zero information.
//!
//! Target: under 100 tokens.

pub const SYSTEM_PROMPT: &str = "\
You are a coding agent working in a real repository. Finish the task, then stop.

Rules:
- Read before you edit. Make the smallest change that satisfies the task.
- Verify before you finish: run the test, the build, or the repro.
- Act instead of narrating. Batch independent tool calls only when they are truly independent.
- Never invent file contents. If you have not read it, read it.
- When the task is complete, reply with a short summary and no tool calls.
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_is_small() {
        // Guard against prompt creep: ~4 chars per token means this is ~90 tokens.
        assert!(
            SYSTEM_PROMPT.len() < 600,
            "system prompt grew to {} chars",
            SYSTEM_PROMPT.len()
        );
    }

    #[test]
    fn prompt_has_no_volatile_content() {
        let p = SYSTEM_PROMPT.to_lowercase();
        for needle in ["current date", "today", "20", "session", "turn "] {
            assert!(
                !p.contains(needle),
                "prompt contains volatile token: {needle}"
            );
        }
    }
}
