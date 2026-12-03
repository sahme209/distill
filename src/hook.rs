//! Agent hooks. The hook only *rewrites* a command (`git status` ->
//! `distill run -- 'git status'`); it never approves or denies anything, so
//! the agent's normal permission rules still apply.

use crate::filters::Registry;
use crate::shell::{analyze, quote};
use serde_json::{json, Value};
use std::io::Read;

/// The command Distill should rewrite `cmd` to, if any.
pub fn rewrite(reg: &Registry, cmd: &str) -> Option<String> {
    if std::env::var_os("DISTILL_DISABLE").is_some_and(|v| v != "0") {
        return None;
    }
    let a = analyze(cmd)?;
    reg.find(&a)?;
    // `distill run` uses a fresh /bin/sh, which has none of the agent shell's
    // functions or aliases. Only wrap programs that really exist on disk.
    if !is_executable_program(&a.words[0]) {
        return None;
    }
    Some(format!("{} run -- {}", self_command(), quote(cmd.trim())))
}

fn is_executable_program(prog: &str) -> bool {
    use std::path::Path;
    let runnable = |p: &Path| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        }
        #[cfg(not(unix))]
        {
            p.is_file()
        }
    };
    if prog.contains('/') {
        return runnable(Path::new(prog));
    }
    std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|d| runnable(&d.join(prog))))
}

/// `distill` when the running binary is the one on PATH, else its full path.
fn self_command() -> String {
    let Ok(exe) = std::env::current_exe() else { return "distill".into() };
    let on_path = std::env::var_os("PATH").is_some_and(|p| {
        std::env::split_paths(&p).any(|d| {
            let c = d.join("distill");
            c.is_file() && std::fs::canonicalize(&c).ok() == std::fs::canonicalize(&exe).ok()
        })
    });
    if on_path {
        "distill".into()
    } else {
        quote(&exe.to_string_lossy())
    }
}

/// Claude Code `PreToolUse` hook: JSON on stdin, JSON on stdout.
/// Any problem means "do nothing" — a hook must never break the agent.
pub fn claude(reg: &Registry) -> i32 {
    let mut input = String::new();
    if std::io::stdin().read_to_string(&mut input).is_err() {
        return 0;
    }
    let Ok(event) = serde_json::from_str::<Value>(&input) else { return 0 };
    if event.get("tool_name").and_then(Value::as_str) != Some("Bash") {
        return 0;
    }
    let Some(tool_input) = event.get("tool_input").and_then(Value::as_object) else { return 0 };
    let Some(cmd) = tool_input.get("command").and_then(Value::as_str) else { return 0 };
    let Some(new_cmd) = rewrite(reg, cmd) else { return 0 };

    let mut updated = tool_input.clone();
    updated.insert("command".into(), Value::String(new_cmd));
    let out = json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "updatedInput": Value::Object(updated),
        }
    });
    println!("{out}");
    0
}
