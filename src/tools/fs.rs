//! Filesystem tools: read, write, edit, glob, grep.

use globset::{Glob, GlobMatcher};
use ignore::WalkBuilder;
use regex::Regex;
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::{arg_bool, arg_str, arg_u64, resolve, Outcome};
use crate::config::Config;
use crate::session::truncate_output;

const MAX_WALK_FILES: usize = 20_000;
const MAX_GREP_MATCHES: usize = 200;
const MAX_SCAN_BYTES: u64 = 4 * 1024 * 1024;

pub fn run(cfg: &Config, name: &str, args: &Value, workspace: &Path, spill_dir: &Path) -> Outcome {
    match name {
        "read" => read(cfg, args, workspace, spill_dir),
        "write" => write(args, workspace),
        "edit" => edit(args, workspace),
        "glob" => glob(args, workspace),
        "grep" => grep(cfg, args, workspace, spill_dir),
        other => Outcome::err(format!("unhandled fs tool: {other}")),
    }
}

fn read(cfg: &Config, args: &Value, workspace: &Path, spill_dir: &Path) -> Outcome {
    let path = match arg_str(args, "path") {
        Ok(p) => resolve(workspace, p),
        Err(e) => return Outcome::err(e),
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => return Outcome::err(format!("cannot read {}: {e}", path.display())),
    };
    let text = match String::from_utf8(bytes) {
        Ok(t) => t,
        Err(e) => {
            return Outcome::err(format!(
                "{} is not UTF-8 text ({} bytes); use bash for binary files",
                path.display(),
                e.as_bytes().len()
            ))
        }
    };

    let offset = arg_u64(args, "offset", 1).max(1) as usize;
    let limit = arg_u64(args, "limit", cfg.tool_output_max_lines as u64) as usize;
    let total = text.lines().count();

    if offset > total && total > 0 {
        return Outcome::err(format!(
            "offset {offset} is past the end of {} ({total} lines)",
            path.display()
        ));
    }

    let mut out = String::new();
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        out.push_str(&format!("{:>6}\t{}\n", i + 1, line));
    }
    let last = (offset - 1 + limit).min(total);
    if last < total {
        out.push_str(&format!(
            "\n[{} of {total} lines shown; continue with offset={}]\n",
            last,
            last + 1
        ));
    }

    Outcome::ok(truncate_output(cfg, spill_dir, "read", &out))
}

fn write(args: &Value, workspace: &Path) -> Outcome {
    let path = match arg_str(args, "path") {
        Ok(p) => resolve(workspace, p),
        Err(e) => return Outcome::err(e),
    };
    let content = match arg_str(args, "content") {
        Ok(c) => c,
        Err(e) => return Outcome::err(e),
    };
    if let Some(parent) = path.parent() {
        if !parent.exists() {
            if let Err(e) = std::fs::create_dir_all(parent) {
                return Outcome::err(format!("cannot create {}: {e}", parent.display()));
            }
        }
    }
    match std::fs::write(&path, content) {
        Ok(_) => Outcome::ok(format!(
            "wrote {} ({} bytes)",
            path.display(),
            content.len()
        )),
        Err(e) => Outcome::err(format!("cannot write {}: {e}", path.display())),
    }
}

fn edit(args: &Value, workspace: &Path) -> Outcome {
    let path = match arg_str(args, "path") {
        Ok(p) => resolve(workspace, p),
        Err(e) => return Outcome::err(e),
    };
    let old = match arg_str(args, "old_string") {
        Ok(s) => s,
        Err(e) => return Outcome::err(e),
    };
    let new = match arg_str(args, "new_string") {
        Ok(s) => s,
        Err(e) => return Outcome::err(e),
    };
    let replace_all = arg_bool(args, "replace_all", false);

    if old.is_empty() {
        return Outcome::err("old_string must not be empty");
    }

    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) => return Outcome::err(format!("cannot read {}: {e}", path.display())),
    };

    // The read tool hands the model LF-only text (str::lines drops the CR), so
    // any multi-line edit comes back LF-only. Matching that against a CRLF file
    // byte-for-byte always fails, so normalise both sides for matching and then
    // restore the file's own convention on write.
    let uses_crlf = text.contains("\r\n");
    let haystack = if uses_crlf {
        text.replace("\r\n", "\n")
    } else {
        text
    };
    let needle = old.replace("\r\n", "\n");
    let replacement = new.replace("\r\n", "\n");

    if needle.is_empty() {
        return Outcome::err("old_string must not be empty");
    }

    let count = haystack.matches(&needle).count();
    if count == 0 {
        return Outcome::err(format!(
            "old_string not found in {}; read the file and copy the text exactly",
            path.display()
        ));
    }
    if count > 1 && !replace_all {
        return Outcome::err(format!(
            "old_string appears {count} times in {}; add surrounding context to make it unique, or pass replace_all",
            path.display()
        ));
    }

    let updated_lf = if replace_all {
        haystack.replace(&needle, &replacement)
    } else {
        haystack.replacen(&needle, &replacement, 1)
    };
    let updated = if uses_crlf {
        updated_lf.replace('\n', "\r\n")
    } else {
        updated_lf
    };

    if let Err(e) = std::fs::write(&path, &updated) {
        return Outcome::err(format!("cannot write {}: {e}", path.display()));
    }
    let replaced = if replace_all { count } else { 1 };
    Outcome::ok(format!(
        "replaced {replaced} occurrence(s) in {}",
        path.display()
    ))
}

fn walk(base: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let walker = WalkBuilder::new(base)
        .require_git(false)
        .git_ignore(true)
        .git_exclude(true)
        .build();
    for entry in walker.flatten() {
        if files.len() >= MAX_WALK_FILES {
            break;
        }
        if entry.file_type().is_some_and(|t| t.is_file()) {
            files.push(entry.into_path());
        }
    }
    files
}

fn glob(args: &Value, workspace: &Path) -> Outcome {
    let pattern = match arg_str(args, "pattern") {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let base = match args.get("path").and_then(Value::as_str) {
        Some(p) => resolve(workspace, p),
        None => workspace.to_path_buf(),
    };
    let matcher: GlobMatcher = match Glob::new(pattern) {
        Ok(g) => g.compile_matcher(),
        Err(e) => return Outcome::err(format!("invalid glob `{pattern}`: {e}")),
    };

    let mut hits: Vec<PathBuf> = Vec::new();
    for file in walk(&base) {
        let rel = file.strip_prefix(&base).unwrap_or(&file);
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if matcher.is_match(rel) || matcher.is_match(name) {
            hits.push(rel.to_path_buf());
        }
    }
    if hits.is_empty() {
        return Outcome::ok(format!(
            "no files match `{pattern}` under {}",
            base.display()
        ));
    }
    hits.sort();
    let shown = hits
        .iter()
        .take(500)
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let tail = if hits.len() > 500 {
        format!("\n... and {} more", hits.len() - 500)
    } else {
        String::new()
    };
    Outcome::ok(format!("{} files\n{shown}{tail}", hits.len()))
}

fn grep(cfg: &Config, args: &Value, workspace: &Path, spill_dir: &Path) -> Outcome {
    let pattern = match arg_str(args, "pattern") {
        Ok(p) => p,
        Err(e) => return Outcome::err(e),
    };
    let mut builder = regex::RegexBuilder::new(pattern);
    builder.case_insensitive(arg_bool(args, "ignore_case", false));
    let re: Regex = match builder.build() {
        Ok(r) => r,
        Err(e) => return Outcome::err(format!("invalid regex `{pattern}`: {e}")),
    };

    let base = match args.get("path").and_then(Value::as_str) {
        Some(p) => resolve(workspace, p),
        None => workspace.to_path_buf(),
    };
    let filter: Option<GlobMatcher> = match args.get("glob").and_then(Value::as_str) {
        Some(g) => match Glob::new(g) {
            Ok(glob) => Some(glob.compile_matcher()),
            Err(e) => return Outcome::err(format!("invalid glob `{g}`: {e}")),
        },
        None => None,
    };

    let targets: Vec<PathBuf> = if base.is_file() {
        vec![base.clone()]
    } else {
        walk(&base)
    };

    let mut out = String::new();
    let mut matches = 0usize;
    let mut scanned = 0usize;

    'files: for file in targets {
        if let Some(m) = &filter {
            let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !(m.is_match(&file) || m.is_match(name)) {
                continue;
            }
        }
        if let Ok(meta) = std::fs::metadata(&file) {
            if meta.len() > MAX_SCAN_BYTES {
                continue;
            }
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        scanned += 1;
        let rel = file.strip_prefix(workspace).unwrap_or(&file);
        for (i, line) in text.lines().enumerate() {
            if !re.is_match(line) {
                continue;
            }
            matches += 1;
            if matches > MAX_GREP_MATCHES {
                out.push_str(&format!("\n... stopped after {MAX_GREP_MATCHES} matches\n"));
                break 'files;
            }
            let shown = clip_chars(line, 400);
            out.push_str(&format!("{}:{}: {}\n", rel.display(), i + 1, shown));
            if out.len() > 24_000 {
                out.push_str("\n... output cap reached\n");
                break 'files;
            }
        }
    }

    if matches == 0 {
        return Outcome::ok(format!(
            "no matches for `{pattern}` ({scanned} files scanned)"
        ));
    }
    Outcome::ok(truncate_output(cfg, spill_dir, "grep", &out))
}

fn clip_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((idx, _)) => &s[..idx],
        None => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cfg() -> Config {
        Config {
            base_url: String::new(),
            api_key: String::new(),
            model: String::new(),
            max_turns: 0,
            max_output_tokens: 0,
            tool_output_max_bytes: 32 * 1024,
            tool_output_max_lines: 2000,
            context_budget_tokens: 0,
            price_input: 0.0,
            price_cached: 0.0,
            price_output: 0.0,
            quiet: true,
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("peng-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn write_then_read_round_trip() {
        let ws = tmp("rw");
        let c = cfg();
        let out = run(
            &c,
            "write",
            &json!({"path":"a/b.txt","content":"hello\nworld\n"}),
            &ws,
            &ws,
        );
        assert!(!out.is_error, "{}", out.text);
        let out = run(&c, "read", &json!({"path":"a/b.txt"}), &ws, &ws);
        assert!(out.text.contains("1\thello"));
        assert!(out.text.contains("2\tworld"));
    }

    #[test]
    fn edit_rejects_ambiguous_match() {
        let ws = tmp("edit");
        let c = cfg();
        run(
            &c,
            "write",
            &json!({"path":"f.txt","content":"x\nx\n"}),
            &ws,
            &ws,
        );
        let out = run(
            &c,
            "edit",
            &json!({"path":"f.txt","old_string":"x","new_string":"y"}),
            &ws,
            &ws,
        );
        assert!(out.is_error);
        assert!(out.text.contains("2 times"));
    }

    #[test]
    fn edit_applies_unique_replacement() {
        let ws = tmp("edit2");
        let c = cfg();
        run(
            &c,
            "write",
            &json!({"path":"f.txt","content":"let a = 1;\n"}),
            &ws,
            &ws,
        );
        let out = run(
            &c,
            "edit",
            &json!({"path":"f.txt","old_string":"let a = 1;","new_string":"let a = 2;"}),
            &ws,
            &ws,
        );
        assert!(!out.is_error, "{}", out.text);
        let got = std::fs::read_to_string(ws.join("f.txt")).unwrap();
        assert_eq!(got, "let a = 2;\n");
    }

    #[test]
    fn glob_and_grep_respect_filters() {
        let ws = tmp("search");
        let c = cfg();
        run(
            &c,
            "write",
            &json!({"path":"src/a.rs","content":"fn alpha() {}\n"}),
            &ws,
            &ws,
        );
        run(
            &c,
            "write",
            &json!({"path":"src/b.py","content":"def alpha(): pass\n"}),
            &ws,
            &ws,
        );
        let g = run(&c, "glob", &json!({"pattern":"**/*.rs"}), &ws, &ws);
        assert!(g.text.contains("a.rs"));
        assert!(!g.text.contains("b.py"));
        let gr = run(
            &c,
            "grep",
            &json!({"pattern":"alpha","glob":"*.py"}),
            &ws,
            &ws,
        );
        assert!(gr.text.contains("b.py"));
        assert!(!gr.text.contains("a.rs"));
    }

    #[test]
    fn edit_works_across_crlf_files() {
        let ws = tmp("crlf");
        let c = cfg();
        // A file written with Windows line endings. `read` splits on \n and
        // strips the \r, so whatever the model copies back is LF-only.
        let w = run(
            &c,
            "write",
            &json!({"path":"w.txt","content":"alpha\r\nbeta\r\ngamma\r\n"}),
            &ws,
            &ws,
        );
        assert!(!w.is_error, "{}", w.text);

        let r = run(&c, "read", &json!({"path":"w.txt"}), &ws, &ws);
        assert!(r.text.contains("alpha"));
        assert!(!r.text.contains('\r'), "read output should not carry CR");

        // The model edits using the text it just read, which is LF-only.
        let e = run(
            &c,
            "edit",
            &json!({"path":"w.txt","old_string":"alpha\nbeta","new_string":"ALPHA\nBETA"}),
            &ws,
            &ws,
        );
        assert!(!e.is_error, "edit failed on a CRLF file: {}", e.text);

        let got = std::fs::read_to_string(ws.join("w.txt")).unwrap();
        assert!(got.contains("ALPHA"), "content unchanged: {got:?}");
        assert!(got.contains("BETA"), "content unchanged: {got:?}");
    }

    #[test]
    fn read_window_reports_remainder() {
        let ws = tmp("window");
        let c = cfg();
        let body: String = (1..=10).map(|i| format!("line{i}\n")).collect();
        run(
            &c,
            "write",
            &json!({"path":"n.txt","content":body}),
            &ws,
            &ws,
        );
        let out = run(
            &c,
            "read",
            &json!({"path":"n.txt","offset":3,"limit":2}),
            &ws,
            &ws,
        );
        assert!(out.text.contains("3\tline3"));
        assert!(out.text.contains("4\tline4"));
        assert!(!out.text.contains("5\tline5"));
        assert!(out.text.contains("offset=5"));
    }
}
