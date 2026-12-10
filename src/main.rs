//! Peng (鹏) — a coding agent harness built to minimise tokens, not to look busy.
//!
//! Design constraints, in priority order:
//!   1. A byte-stable request prefix, so the provider's prompt cache stays hot.
//!   2. A six-tool surface with terse schemas, because schemas are re-sent on
//!      every single turn.
//!   3. Tool output that is clipped at the source and spilled to disk, because
//!      history is the only thing that grows super-linearly with turn count.
//!
//! Everything else — pretty TUI, plugins, memory subsystems — is deliberately
//! absent.

#![forbid(unsafe_code)]

mod config;
mod llm;
mod prompt;
mod session;
mod tools;
mod usage;

use serde_json::{json, Value};
use std::io::Write;
use std::path::PathBuf;
use std::time::Instant;

use config::Config;
use llm::LlmClient;
use session::{Message, Role};
use usage::Usage;

const VERSION: &str = env!("CARGO_PKG_VERSION");

struct Report {
    turns: u32,
    usage: Usage,
    elapsed_s: f64,
    finished: bool,
    reason: String,
    /// Characters of reasoning the model emitted. Not sent back, but billed.
    reasoning_chars: usize,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match dispatch_cli(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("peng: {e}");
            1
        }
    };
    std::process::exit(code);
}

fn dispatch_cli(args: &[String]) -> Result<i32, String> {
    let mut task: Option<String> = None;
    let mut task_file: Option<String> = None;
    let mut workspace = PathBuf::from(".");
    let mut inspect = false;
    let mut json_out = false;
    let mut max_turns: Option<u32> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version" | "-V" => {
                println!("peng {VERSION}");
                return Ok(0);
            }
            "--help" | "-h" => {
                print_help();
                return Ok(0);
            }
            "--inspect" => inspect = true,
            "--json" => json_out = true,
            "--task-file" => {
                i += 1;
                task_file = Some(args.get(i).ok_or("--task-file needs a path")?.clone());
            }
            "--max-turns" => {
                i += 1;
                max_turns = Some(
                    args.get(i)
                        .ok_or("--max-turns needs a number")?
                        .parse()
                        .map_err(|_| "--max-turns must be an integer")?,
                );
            }
            "-C" | "--workspace" => {
                i += 1;
                workspace = PathBuf::from(args.get(i).ok_or("-C needs a directory")?);
            }
            other if other.starts_with('-') => return Err(format!("unknown flag: {other}")),
            other => task = Some(other.to_string()),
        }
        i += 1;
    }

    if inspect {
        print_inspect();
        return Ok(0);
    }

    let workspace = workspace
        .canonicalize()
        .map_err(|e| format!("workspace {}: {e}", workspace.display()))?;

    // Harbor's command-agent contract: the task text arrives in INSTRUCTION_FILE.
    let task = match (task, task_file) {
        (Some(t), _) => t,
        (None, Some(f)) => {
            std::fs::read_to_string(&f).map_err(|e| format!("cannot read task file {f}: {e}"))?
        }
        (None, None) => match std::env::var("INSTRUCTION_FILE") {
            Ok(f) => std::fs::read_to_string(&f)
                .map_err(|e| format!("cannot read INSTRUCTION_FILE {f}: {e}"))?,
            Err(_) => {
                return Err(
                    "no task given (pass a task string, --task-file, or INSTRUCTION_FILE)".into(),
                )
            }
        },
    };

    let mut cfg = Config::from_env()?;
    if let Some(m) = max_turns {
        cfg.max_turns = m;
    }

    let report = run_agent(&cfg, task.trim(), &workspace)?;

    if json_out {
        println!(
            "{}",
            json!({
                "harness": "peng",
                "version": VERSION,
                "model": cfg.model,
                "turns": report.turns,
                "finished": report.finished,
                "stop_reason": report.reason,
                "prompt_tokens": report.usage.prompt_tokens,
                "cache_hit_tokens": report.usage.cache_hit_tokens,
                "cache_hit_rate": report.usage.cache_hit_rate(),
                "uncached_tokens": report.usage.uncached(),
                "completion_tokens": report.usage.completion_tokens,
                "reasoning_chars": report.reasoning_chars,
                "cost_usd": report.usage.cost_usd(&cfg),
                "elapsed_s": report.elapsed_s,
            })
        );
    } else {
        eprintln!(
            "\n[peng] {}",
            report.usage.report(&cfg, report.turns, report.elapsed_s)
        );
    }

    Ok(if report.finished { 0 } else { 2 })
}

fn print_help() {
    println!(
        "peng {VERSION} — token-obsessed coding agent harness

USAGE:
    peng [OPTIONS] [TASK]
    peng --inspect

OPTIONS:
    -C, --workspace <DIR>   Work in DIR (default: cwd)
        --task-file <PATH>  Read the task from a file
        --max-turns <N>     Turn ceiling (default: $PENG_MAX_TURNS or 60)
        --json              Emit a machine-readable run summary
        --inspect           Print the fixed per-request token overhead and exit
    -V, --version
    -h, --help

ENVIRONMENT:
    PENG_API_KEY            API key (falls back to DEEPSEEK_API_KEY / OPENAI_API_KEY)
    PENG_BASE_URL           Base URL (default: https://api.deepseek.com)
    PENG_MODEL              Model id (default: deepseek-flash)"
    );
}

/// Print the overhead that is paid on every request, so the number stays honest.
fn print_inspect() {
    let specs = tools::specs();
    let schema_json = serde_json::to_string(&specs).unwrap_or_default();
    let prompt_chars = prompt::SYSTEM_PROMPT.len();
    let total_chars = prompt_chars + schema_json.len();

    println!("peng {VERSION} — fixed request overhead");
    println!("  tools:            {}", tools::names().join(", "));
    println!(
        "  system prompt:    {prompt_chars} chars (~{} tokens)",
        prompt_chars / 4
    );
    println!(
        "  tool schemas:     {} bytes (~{} tokens)",
        schema_json.len(),
        schema_json.len() / 4
    );
    println!(
        "  total per request: {total_chars} chars (~{} tokens)",
        total_chars / 4
    );
    println!();
    println!("reference: kunkun v0.9 carried 20 tools and 10,664 bytes of schema,");
    println!("           producing a measured 6,472 input tokens on turn 0.");
}

fn run_agent(cfg: &Config, task: &str, workspace: &std::path::Path) -> Result<Report, String> {
    let specs = tools::specs();
    let client = LlmClient::new(cfg.clone());
    let spill_dir = workspace.join(".peng").join("spill");

    let mut msgs = vec![Message::system(prompt::SYSTEM_PROMPT), Message::user(task)];

    let mut usage = Usage::default();
    let mut turns = 0u32;
    let start = Instant::now();
    let mut finished = false;
    let mut reason = String::from("max_turns");
    let mut reasoning_chars = 0usize;

    while turns < cfg.max_turns {
        turns += 1;

        let turn = client.chat(
            &msgs,
            &specs,
            &mut |t| {
                print!("{t}");
                let _ = std::io::stdout().flush();
            },
            &mut |_r| {},
        )?;
        usage.add(&turn.usage);
        reasoning_chars += turn.reasoning.as_deref().map(str::len).unwrap_or(0);

        if turn.tool_calls.is_empty() {
            if let Some(text) = &turn.text {
                if !text.ends_with('\n') {
                    println!();
                }
            }
            msgs.push(Message::assistant(turn.text.clone(), vec![]));
            finished = true;
            reason = turn.finish_reason.unwrap_or_else(|| "end_turn".into());
            break;
        }

        msgs.push(Message::assistant(
            turn.text.clone(),
            turn.tool_calls.clone(),
        ));

        for call in &turn.tool_calls {
            let args: Value = serde_json::from_str(&call.arguments).unwrap_or_else(|_| json!({}));
            let preview = args
                .get("command")
                .or_else(|| args.get("path"))
                .or_else(|| args.get("pattern"))
                .and_then(Value::as_str)
                .unwrap_or("");
            if !cfg.quiet {
                eprintln!("  · {}({})", call.name, truncate_line(preview, 70));
            }
            let outcome = tools::dispatch(cfg, &call.name, &args, workspace, &spill_dir);
            if outcome.is_error && !cfg.quiet {
                eprintln!("    ! {}", truncate_line(&outcome.text, 120));
            }
            msgs.push(Message::tool_result(&call.id, outcome.text));
        }

        if session::conversation_tokens(&msgs) > cfg.context_budget_tokens {
            let dropped = compact(&mut msgs);
            eprintln!(
                "  ~ context over budget ({} tokens); elided {dropped} earlier messages",
                session::conversation_tokens(&msgs)
            );
            if dropped == 0 {
                reason = "context_exhausted".into();
                break;
            }
        }
    }

    Ok(Report {
        turns,
        usage,
        elapsed_s: start.elapsed().as_secs_f64(),
        finished,
        reason,
        reasoning_chars,
    })
}

/// Drop the oldest tool exchanges, keeping the system prompt and the task.
///
/// This costs a cache re-write from the cut point onward, so it is the last
/// resort — truncation at the tool boundary is what keeps it rare.
///
/// The cut must land on an assistant turn. A turn can emit several tool calls,
/// so message parity is not a reliable guide: cutting blindly can leave a
/// `tool` message with no preceding `assistant` tool_call, which the API
/// rejects outright.
fn compact(msgs: &mut Vec<Message>) -> usize {
    const KEEP_RECENT: usize = 8;
    if msgs.len() <= 2 + KEEP_RECENT {
        return 0;
    }
    let limit = msgs.len() - KEEP_RECENT;
    let Some(cut_end) = (3..=limit).rev().find(|&i| msgs[i].role == Role::Assistant) else {
        return 0;
    };
    let dropped = cut_end - 2;
    if dropped == 0 {
        return 0;
    }
    msgs.drain(2..cut_end);
    msgs.insert(
        2,
        Message::user(format!(
            "[{dropped} earlier messages elided to stay inside the context budget]"
        )),
    );
    dropped
}

fn truncate_line(s: &str, max: usize) -> String {
    let s = s.replace('\n', " ");
    if s.chars().count() <= max {
        return s;
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use session::{Role, ToolCall};

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.into(),
            name: "bash".into(),
            arguments: "{}".into(),
        }
    }

    /// Compaction must never leave a tool message stranded behind the
    /// placeholder: OpenAI-compatible APIs reject a `tool` role that is not
    /// answering a preceding `assistant` tool_call.
    #[test]
    fn compact_never_orphans_a_tool_message() {
        let mut msgs = vec![Message::system("s"), Message::user("t")];
        // Five turns of two tool calls each: the assistant is not at a fixed
        // parity, which is exactly the case that breaks a naive cut.
        for t in 0..5 {
            msgs.push(Message::assistant(
                None,
                vec![call(&format!("a{t}")), call(&format!("b{t}"))],
            ));
            msgs.push(Message::tool_result(format!("a{t}"), "out"));
            msgs.push(Message::tool_result(format!("b{t}"), "out"));
        }

        let dropped = compact(&mut msgs);
        assert!(dropped > 0, "test setup did not trigger compaction");
        assert_eq!(msgs[3].role, Role::Assistant, "cut must land on a turn");
    }

    #[test]
    fn compact_drops_the_oldest_exchanges() {
        let mut msgs = vec![Message::system("s"), Message::user("t")];
        for t in 0..8 {
            msgs.push(Message::assistant(None, vec![call(&format!("c{t}"))]));
            msgs.push(Message::tool_result(format!("c{t}"), "out"));
        }
        let before = msgs.len();
        let dropped = compact(&mut msgs);
        assert!(dropped > 0);
        assert!(msgs.len() < before);
        assert_eq!(msgs[0].role, Role::System);
        assert_eq!(msgs[1].role, Role::User);
    }
}
