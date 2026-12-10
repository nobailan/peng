//! Tool surface.
//!
//! Six tools, terse descriptions, and no prose catalogue in the system prompt.
//! Every schema byte rides along on every request, so the schema *is* the
//! prompt here. Adding a seventh tool has to earn its tokens.

pub mod fs;
pub mod shell;

use serde_json::{json, Value};
use std::path::Path;

use crate::config::Config;

pub struct Outcome {
    pub text: String,
    pub is_error: bool,
}

impl Outcome {
    pub fn ok(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: false,
        }
    }
    pub fn err(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            is_error: true,
        }
    }
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

/// The wire-format tool list. Order is fixed so the prefix is byte-stable.
pub fn specs() -> Vec<Value> {
    vec![
        json!({"type":"function","function":{
            "name":"bash",
            "description":"Run a shell command in the working directory. Returns combined stdout and stderr plus the exit code. Use for builds, tests, git, and anything the other tools cannot express.",
            "parameters": obj(json!({
                "command": {"type":"string","description":"Shell command to run."},
                "timeout_secs": {"type":"integer","description":"Kill after this many seconds. Default 120."}
            }), &["command"])
        }}),
        json!({"type":"function","function":{
            "name":"read",
            "description":"Read a text file as numbered lines. Supports reading a window of a large file.",
            "parameters": obj(json!({
                "path": {"type":"string","description":"File path, relative to the working directory or absolute."},
                "offset": {"type":"integer","description":"First line, 1-based. Default 1."},
                "limit": {"type":"integer","description":"Maximum lines to return. Default 2000."}
            }), &["path"])
        }}),
        json!({"type":"function","function":{
            "name":"write",
            "description":"Create a file or overwrite it completely. Creates parent directories.",
            "parameters": obj(json!({
                "path": {"type":"string","description":"File path."},
                "content": {"type":"string","description":"Full file content."}
            }), &["path","content"])
        }}),
        json!({"type":"function","function":{
            "name":"edit",
            "description":"Replace an exact string in a file. Fails if the string is absent or appears more than once, so include enough context to be unique.",
            "parameters": obj(json!({
                "path": {"type":"string","description":"File path."},
                "old_string": {"type":"string","description":"Exact text to replace."},
                "new_string": {"type":"string","description":"Replacement text."},
                "replace_all": {"type":"boolean","description":"Replace every occurrence. Default false."}
            }), &["path","old_string","new_string"])
        }}),
        json!({"type":"function","function":{
            "name":"glob",
            "description":"Find files by glob pattern, respecting .gitignore. Returns matching paths sorted by depth.",
            "parameters": obj(json!({
                "pattern": {"type":"string","description":"Glob such as '**/*.rs' or 'src/**/*.py'."},
                "path": {"type":"string","description":"Directory to search. Default the working directory."}
            }), &["pattern"])
        }}),
        json!({"type":"function","function":{
            "name":"grep",
            "description":"Search file contents with a regular expression, respecting .gitignore. Returns path:line: text.",
            "parameters": obj(json!({
                "pattern": {"type":"string","description":"Rust/RE2-style regular expression."},
                "path": {"type":"string","description":"Directory or file to search. Default the working directory."},
                "glob": {"type":"string","description":"Only search files matching this glob, e.g. '*.rs'."},
                "ignore_case": {"type":"boolean","description":"Case-insensitive match. Default false."}
            }), &["pattern"])
        }}),
    ]
}

pub fn names() -> Vec<&'static str> {
    vec!["bash", "read", "write", "edit", "glob", "grep"]
}

pub fn dispatch(
    cfg: &Config,
    name: &str,
    args: &Value,
    workspace: &Path,
    spill_dir: &Path,
) -> Outcome {
    match name {
        "bash" => shell::run(cfg, args, workspace, spill_dir),
        "read" | "write" | "edit" | "glob" | "grep" => {
            fs::run(cfg, name, args, workspace, spill_dir)
        }
        other => Outcome::err(format!("unknown tool: {other}")),
    }
}

pub fn arg_str<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("missing required string argument `{key}`"))
}

pub fn arg_u64(args: &Value, key: &str, default: u64) -> u64 {
    args.get(key).and_then(Value::as_u64).unwrap_or(default)
}

pub fn arg_bool(args: &Value, key: &str, default: bool) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(default)
}

pub fn resolve(workspace: &Path, path: &str) -> std::path::PathBuf {
    let p = Path::new(path);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        workspace.join(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn surface_is_six_tools() {
        assert_eq!(specs().len(), 6);
        assert_eq!(names().len(), 6);
    }

    #[test]
    fn schema_size_stays_small() {
        let json = serde_json::to_string(&specs()).unwrap();
        // kunkun's 20-tool surface was ~10.7 KB. Budget here is a quarter of that.
        assert!(
            json.len() < 4_500,
            "tool schema grew to {} bytes",
            json.len()
        );
    }

    #[test]
    fn specs_are_byte_stable() {
        let a = serde_json::to_string(&specs()).unwrap();
        let b = serde_json::to_string(&specs()).unwrap();
        assert_eq!(a, b, "tool specs must be deterministic for prefix caching");
    }
}
