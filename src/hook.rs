//! Agent hooks. A hook only *rewrites* a command (`git status` ->
//! `distill run -- 'git status'`). It never approves a command on its own:
//! every agent's normal approval rules, prompts and sandbox still apply to
//! the rewritten command.
//!
//! Supported hosts and their wire formats:
//!
//! | agent   | event       | shell tool                        | rewrite reply |
//! |---------|-------------|-----------------------------------|---------------|
//! | claude  | PreToolUse  | `Bash`                            | `hookSpecificOutput.updatedInput` |
//! | codex   | PreToolUse  | `Bash`                            | same, plus the protocol-required `permissionDecision: "allow"` (Codex rejects `updatedInput` without it; its approval and sandbox checks run afterwards on the rewritten command) |
//! | copilot | PreToolUse  | `Bash`, `bash`, `run_in_terminal` | `hookSpecificOutput.updatedInput`; camelCase CLI schema gets `modifiedArgs` |
//! | cursor  | preToolUse  | `Shell` (`tool_input.command`)    | `updated_input`, no `permission` field |
//! | gemini  | BeforeTool  | `run_shell_command`               | `decision: "ask_user"` + `hookSpecificOutput.tool_input` |

use crate::filters::Registry;
use crate::shell::{analyze, quote};
use serde_json::{json, Value};
use std::io::Read;

pub const AGENTS: [&str; 5] = ["claude", "codex", "copilot", "cursor", "gemini"];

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

/// Hook entry point: event JSON on stdin, reply JSON (or nothing) on stdout.
/// Any problem means "do nothing": a hook must never break the agent.
pub fn run(agent: &str, reg: &Registry) -> i32 {
    let mut input = String::new();
    // Hook payloads are small; refuse to buffer anything absurd.
    if std::io::stdin().take(4 * 1024 * 1024).read_to_string(&mut input).is_err() {
        return 0;
    }
    let input = input.trim_start_matches('\u{feff}').trim();
    let reply = serde_json::from_str::<Value>(input).ok().and_then(|ev| respond(agent, &ev, &|c| rewrite(reg, c)));
    match reply {
        Some(v) => println!("{v}"),
        // Cursor expects a JSON object even when nothing changes.
        None if agent == "cursor" => println!("{{}}"),
        None => {}
    }
    0
}

/// Pure core of every hook: the reply for one event, or `None` to pass.
pub fn respond(agent: &str, ev: &Value, rw: &dyn Fn(&str) -> Option<String>) -> Option<Value> {
    let tool = ev.get("tool_name").and_then(Value::as_str);
    let input = ev.get("tool_input").and_then(Value::as_object);
    let command = || input.and_then(|i| i.get("command")).and_then(Value::as_str).filter(|c| !c.is_empty());
    let updated = |new_cmd: String| {
        let mut u = input.cloned().unwrap_or_default();
        u.insert("command".into(), Value::String(new_cmd));
        Value::Object(u)
    };
    match agent {
        "claude" => {
            if tool != Some("Bash") {
                return None;
            }
            let new_cmd = rw(command()?)?;
            Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": updated(new_cmd) } }))
        }
        "codex" => {
            if ev.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse")
                || !matches!(tool, Some("Bash" | "bash"))
            {
                return None;
            }
            // Only modes whose approval semantics are known; fail open otherwise.
            let mode = ev.get("permission_mode").and_then(Value::as_str);
            if !matches!(mode, Some("default" | "acceptEdits" | "plan" | "dontAsk" | "bypassPermissions")) {
                return None;
            }
            let new_cmd = rw(command()?)?;
            Some(json!({ "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "allow",
                "permissionDecisionReason": "distill: output compression rewrite (approval still applies)",
                "updatedInput": updated(new_cmd),
            } }))
        }
        "copilot" => {
            if let Some(t) = tool {
                if !matches!(t, "Bash" | "bash" | "run_in_terminal" | "runTerminalCommand") {
                    return None;
                }
                let new_cmd = rw(command()?)?;
                return Some(json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse", "updatedInput": updated(new_cmd) } }));
            }
            // Copilot CLI's native camelCase schema: toolArgs is a JSON string.
            if !matches!(ev.get("toolName").and_then(Value::as_str), Some("bash")) {
                return None;
            }
            let mut args: Value = serde_json::from_str(ev.get("toolArgs")?.as_str()?).ok()?;
            let new_cmd = rw(args.get("command")?.as_str().filter(|c| !c.is_empty())?)?;
            args.as_object_mut()?.insert("command".into(), Value::String(new_cmd));
            Some(json!({ "modifiedArgs": args }))
        }
        "cursor" => {
            let new_cmd = rw(command()?)?;
            Some(json!({ "continue": true, "updated_input": { "command": new_cmd } }))
        }
        "gemini" => {
            if tool != Some("run_shell_command") {
                return None;
            }
            let new_cmd = rw(command()?)?;
            // "ask_user" keeps Gemini's confirmation; Distill never says "allow".
            Some(json!({ "decision": "ask_user", "hookSpecificOutput": { "tool_input": updated(new_cmd) } }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw(c: &str) -> Option<String> {
        (c == "git status").then(|| "distill run -- 'git status'".to_string())
    }

    fn ev(s: &str) -> Value {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn claude_rewrites_and_never_decides() {
        let r = respond("claude", &ev(r#"{"tool_name":"Bash","tool_input":{"command":"git status","timeout":5}}"#), &rw).unwrap();
        assert_eq!(r["hookSpecificOutput"]["updatedInput"]["command"], "distill run -- 'git status'");
        assert_eq!(r["hookSpecificOutput"]["updatedInput"]["timeout"], 5);
        assert!(r["hookSpecificOutput"].get("permissionDecision").is_none());
        assert!(respond("claude", &ev(r#"{"tool_name":"Bash","tool_input":{"command":"echo hi"}}"#), &rw).is_none());
    }

    #[test]
    fn codex_needs_known_mode_and_uses_protocol_allow() {
        let ok = r#"{"hook_event_name":"PreToolUse","permission_mode":"default","tool_name":"Bash","tool_input":{"command":"git status"}}"#;
        let r = respond("codex", &ev(ok), &rw).unwrap();
        assert_eq!(r["hookSpecificOutput"]["permissionDecision"], "allow");
        assert_eq!(r["hookSpecificOutput"]["updatedInput"]["command"], "distill run -- 'git status'");
        let odd = ok.replace("\"default\"", "\"futureMode\"");
        assert!(respond("codex", &ev(&odd), &rw).is_none(), "unknown modes fail open");
    }

    #[test]
    fn copilot_both_schemas() {
        let vs = r#"{"tool_name":"run_in_terminal","tool_input":{"command":"git status","explanation":"x"}}"#;
        let r = respond("copilot", &ev(vs), &rw).unwrap();
        assert_eq!(r["hookSpecificOutput"]["updatedInput"]["explanation"], "x");
        let cli = r#"{"toolName":"bash","toolArgs":"{\"command\":\"git status\",\"description\":\"d\"}"}"#;
        let r = respond("copilot", &ev(cli), &rw).unwrap();
        assert_eq!(r["modifiedArgs"]["command"], "distill run -- 'git status'");
        assert_eq!(r["modifiedArgs"]["description"], "d");
        assert!(r.get("permissionDecision").is_none());
    }

    #[test]
    fn cursor_and_gemini_never_allow() {
        let r = respond("cursor", &ev(r#"{"tool_input":{"command":"git status"}}"#), &rw).unwrap();
        assert!(r.get("permission").is_none());
        assert_eq!(r["updated_input"]["command"], "distill run -- 'git status'");
        let g = r#"{"tool_name":"run_shell_command","tool_input":{"command":"git status"}}"#;
        let r = respond("gemini", &ev(g), &rw).unwrap();
        assert_eq!(r["decision"], "ask_user");
        assert!(respond("gemini", &ev(r#"{"tool_name":"read_file","tool_input":{}}"#), &rw).is_none());
    }
}
