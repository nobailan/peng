//! Shell execution.
//!
//! Output goes to a scratch file rather than a pipe. That buys two things:
//! no deadlock when a child floods the pipe buffer, and a trivially killable
//! timeout because nothing is blocked on a reader thread.

use serde_json::Value;
use std::fs::File;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use super::{arg_str, arg_u64, Outcome};
use crate::config::Config;

pub fn run(cfg: &Config, args: &Value, workspace: &Path, spill_dir: &Path) -> Outcome {
    let command = match arg_str(args, "command") {
        Ok(c) => c,
        Err(e) => return Outcome::err(e),
    };
    let timeout_s = arg_u64(args, "timeout_secs", 120).clamp(1, 3_600);

    let scratch = std::env::temp_dir().join(format!(
        "peng-bash-{}-{}.out",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));

    let file = match File::create(&scratch) {
        Ok(f) => f,
        Err(e) => return Outcome::err(format!("cannot create scratch file: {e}")),
    };
    let err_file = match file.try_clone() {
        Ok(f) => f,
        Err(e) => return Outcome::err(format!("cannot clone scratch handle: {e}")),
    };

    let mut cmd = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.arg("/C").arg(command);
        c
    } else {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command);
        c
    };

    let child = cmd
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::from(file))
        .stderr(Stdio::from(err_file))
        .spawn();

    let mut child = match child {
        Ok(c) => c,
        Err(e) => return Outcome::err(format!("cannot spawn shell: {e}")),
    };

    let start = Instant::now();
    let deadline = Duration::from_secs(timeout_s);
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) => {
                if start.elapsed() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    timed_out = true;
                    break None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Outcome::err(format!("wait failed: {e}")),
        }
    };

    let raw = std::fs::read(&scratch).unwrap_or_default();
    let _ = std::fs::remove_file(&scratch);
    let text = String::from_utf8_lossy(&raw).to_string();

    let body = crate::session::truncate_output(cfg, spill_dir, "bash", &text);

    if timed_out {
        return Outcome::err(format!(
            "command timed out after {timeout_s}s and was killed\n{body}"
        ));
    }

    let code = status.map(|s| s.code().unwrap_or(-1)).unwrap_or(-1);
    // A non-zero exit is information, not a harness failure: the model usually
    // wants to read the compiler or test output and keep going. Only a kill is
    // reported as an error, because that is a harness decision.
    Outcome::ok(format!("exit_code={code}\n{body}"))
}
