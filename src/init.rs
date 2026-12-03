//! `distill init <agent>`: register the hook in an agent's config file.
//!
//! Every target is a JSON file with a list of hook entries under one event
//! key. Entries are either nested (`{matcher, hooks: [{type, command}]}`, as
//! in Claude Code, Codex and Gemini CLI) or flat (`{command, ...}`, as in
//! Cursor and Copilot). The installer only ever adds or removes its own
//! entry, keeps a backup, and writes atomically.

use crate::config::home_dir;
use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

struct Target {
    agent: &'static str,
    path: PathBuf,
    /// Key under `hooks` holding the entry list.
    event: &'static str,
    /// Tool matcher for nested entries; `None` for flat entries.
    matcher: Option<&'static str>,
    /// Flat entries: extra fields next to `command`.
    flat_extra: Value,
    /// Top-level fields a new file starts with.
    root_defaults: Value,
    /// Shown after installing.
    note: &'static str,
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|d| !d.is_empty()).map(PathBuf::from)
}

fn target(agent: &str) -> Result<Target> {
    let home = || home_dir().context("HOME is unset");
    Ok(match agent {
        "claude" => Target {
            agent: "claude",
            path: env_dir("CLAUDE_CONFIG_DIR").map_or_else(|| home().map(|h| h.join(".claude")), Ok)?.join("settings.json"),
            event: "PreToolUse",
            matcher: Some("Bash"),
            flat_extra: json!({}),
            root_defaults: json!({}),
            note: "New Claude Code sessions will distill shell output.",
        },
        "codex" => Target {
            agent: "codex",
            path: env_dir("CODEX_HOME").map_or_else(|| home().map(|h| h.join(".codex")), Ok)?.join("hooks.json"),
            event: "PreToolUse",
            matcher: Some("Bash"),
            flat_extra: json!({}),
            root_defaults: json!({}),
            note: "New Codex sessions will distill shell output. Codex still asks for approval as usual.",
        },
        "gemini" => Target {
            agent: "gemini",
            path: home()?.join(".gemini").join("settings.json"),
            event: "BeforeTool",
            matcher: Some("run_shell_command"),
            flat_extra: json!({}),
            root_defaults: json!({}),
            note: "Experimental: Gemini CLI will ask you to confirm each rewritten command.",
        },
        "cursor" => Target {
            agent: "cursor",
            path: home()?.join(".cursor").join("hooks.json"),
            event: "preToolUse",
            matcher: None,
            flat_extra: json!({ "matcher": "Shell" }),
            root_defaults: json!({ "version": 1 }),
            note: "Experimental: Cursor reloads hooks.json automatically.",
        },
        "copilot" => Target {
            agent: "copilot",
            // Copilot reads hooks per repository.
            path: std::env::current_dir()?.join(".github").join("hooks").join("distill.json"),
            event: "PreToolUse",
            matcher: None,
            flat_extra: json!({ "type": "command", "cwd": ".", "timeout": 5 }),
            root_defaults: json!({ "version": 1 }),
            note: "Experimental: installed for this repository only (VS Code Copilot Chat and Copilot CLI).",
        },
        other => bail!("unknown agent {other:?}"),
    })
}

fn hook_cmd(agent: &str) -> String {
    format!("distill hook {agent}")
}

fn is_ours(cmd: &str, agent: &str) -> bool {
    cmd.trim_start_matches(['\'', '"']).contains("distill") && cmd.contains(&format!("hook {agent}"))
}

/// Every hook command registered under the target's event.
fn hook_commands(root: &Value, t: &Target) -> Vec<String> {
    let list = root.pointer(&format!("/hooks/{}", t.event)).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = Vec::new();
    for e in list {
        if let Some(c) = e.get("command").and_then(Value::as_str) {
            out.push(c.to_string());
        }
        for h in e.get("hooks").and_then(Value::as_array).into_iter().flatten() {
            if let Some(c) = h.get("command").and_then(Value::as_str) {
                out.push(c.to_string());
            }
        }
    }
    out
}

fn entry(t: &Target) -> Value {
    let cmd = hook_cmd(t.agent);
    match t.matcher {
        Some(m) => json!({ "matcher": m, "hooks": [ { "type": "command", "command": cmd } ] }),
        None => {
            let mut e = t.flat_extra.clone();
            e.as_object_mut().unwrap().insert("command".into(), Value::String(cmd));
            e
        }
    }
}

pub fn snippet(agent: &str) -> Result<String> {
    let t = target(agent)?;
    let mut root = t.root_defaults.clone();
    root.as_object_mut().unwrap().insert("hooks".into(), json!({ t.event: [entry(&t)] }));
    Ok(format!("// {}\n{}", t.path.display(), serde_json::to_string_pretty(&root)?))
}

pub fn install(agent: &str, uninstall: bool, force: bool) -> Result<()> {
    let t = target(agent)?;
    let path = &t.path;
    let mut root: Value = match std::fs::read_to_string(path) {
        Ok(text) if !text.trim().is_empty() => serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .with_context(|| format!("{} is not valid JSON; not touching it", path.display()))?,
        _ => t.root_defaults.clone(),
    };
    if !root.is_object() {
        bail!("{} is not a JSON object; not touching it", path.display());
    }

    let existing = hook_commands(&root, &t);
    let installed = existing.iter().any(|c| is_ours(c, agent));
    if !uninstall {
        if installed {
            println!("Distill hook is already installed in {}", path.display());
            return Ok(());
        }
        let rewriters: Vec<&String> = existing.iter().filter(|c| c.contains("rtk")).collect();
        if !rewriters.is_empty() && !force {
            bail!(
                "another command-rewriting hook is installed ({}). Two rewriters on the same \
                 command fight each other. Remove it first (for RTK: `rtk init --uninstall` for that \
                 agent), or pass --force to install anyway.",
                rewriters.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            );
        }
    } else if !installed {
        println!("Distill hook is not installed in {}", path.display());
        return Ok(());
    }

    if path.exists() {
        let backup = path.with_extension("json.distill-backup");
        std::fs::copy(path, &backup).with_context(|| format!("backing up to {}", backup.display()))?;
        println!("Backup: {}", backup.display());
    }

    let obj = root.as_object_mut().unwrap();
    for (k, v) in t.root_defaults.as_object().unwrap() {
        obj.entry(k.clone()).or_insert(v.clone());
    }
    let hooks = obj.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        bail!("`hooks` in {} is not an object; not touching it", path.display());
    }
    let list = hooks.as_object_mut().unwrap().entry(t.event).or_insert_with(|| json!([]));
    let Some(list) = list.as_array_mut() else {
        bail!("`hooks.{}` in {} is not an array; not touching it", t.event, path.display());
    };

    if uninstall {
        list.retain(|e| !e.get("command").and_then(Value::as_str).is_some_and(|c| is_ours(c, agent)));
        for e in list.iter_mut() {
            if let Some(hs) = e.get_mut("hooks").and_then(Value::as_array_mut) {
                hs.retain(|h| !h.get("command").and_then(Value::as_str).is_some_and(|c| is_ours(c, agent)));
            }
        }
        list.retain(|e| e.get("hooks").and_then(Value::as_array).is_none_or(|h| !h.is_empty()));
        if list.is_empty() {
            hooks.as_object_mut().unwrap().remove(t.event);
        }
        if hooks.as_object().is_some_and(Map::is_empty) {
            root.as_object_mut().unwrap().remove("hooks");
        }
    } else {
        list.push(entry(&t));
    }

    // A file Distill created and emptied again is removed entirely.
    let leftover = root.as_object().is_some_and(|o| o.keys().all(|k| t.root_defaults.get(k).is_some()));
    if uninstall && leftover && agent == "copilot" {
        std::fs::remove_file(path)?;
        println!("Removed {}", path.display());
        return Ok(());
    }

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&root)? + "\n";
    let tmp = path.with_extension("json.distill-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    if uninstall {
        println!("Removed the Distill hook from {}", path.display());
    } else {
        println!("Installed the Distill hook in {}", path.display());
        println!("{} Check with: distill rewrite 'git status'", t.note);
    }
    Ok(())
}
