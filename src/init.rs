//! `distill init claude`: register the hook in Claude Code's user settings.

use crate::config::home_dir;
use anyhow::{bail, Context, Result};
use serde_json::{json, Map, Value};
use std::path::PathBuf;

const HOOK_CMD: &str = "distill hook claude";

fn settings_path() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir).join("settings.json"));
    }
    Ok(home_dir().context("HOME is unset")?.join(".claude").join("settings.json"))
}

fn is_ours(cmd: &str) -> bool {
    cmd.trim_start_matches(['\'', '"']).contains("distill") && cmd.contains("hook claude")
}

fn bash_hook_commands(settings: &Value) -> Vec<String> {
    settings
        .pointer("/hooks/PreToolUse")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|m| m.get("matcher").and_then(Value::as_str).is_some_and(|s| s.contains("Bash") || s == "*"))
        .flat_map(|m| m.get("hooks").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter_map(|h| h.get("command").and_then(Value::as_str).map(str::to_string))
        .collect()
}

pub fn snippet() -> String {
    serde_json::to_string_pretty(&json!({
        "hooks": { "PreToolUse": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": HOOK_CMD } ] } ] }
    }))
    .unwrap()
}

pub fn claude(uninstall: bool, force: bool) -> Result<()> {
    let path = settings_path()?;
    let mut settings: Value = match std::fs::read_to_string(&path) {
        Ok(t) if !t.trim().is_empty() => {
            serde_json::from_str(&t).with_context(|| format!("{} is not valid JSON; not touching it", path.display()))?
        }
        _ => json!({}),
    };
    if !settings.is_object() {
        bail!("{} is not a JSON object; not touching it", path.display());
    }

    let existing = bash_hook_commands(&settings);
    let installed = existing.iter().any(|c| is_ours(c));

    if !uninstall {
        if installed {
            println!("Distill hook is already installed in {}", path.display());
            return Ok(());
        }
        let rewriters: Vec<&String> = existing.iter().filter(|c| c.contains("rtk")).collect();
        if !rewriters.is_empty() && !force {
            bail!(
                "another command-rewriting hook is installed ({}). Two rewriters on the same \
                 command fight each other. Remove it first (for RTK: `rtk init -g --uninstall`), \
                 or pass --force to install anyway.",
                rewriters.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            );
        }
    } else if !installed {
        println!("Distill hook is not installed in {}", path.display());
        return Ok(());
    }

    if path.exists() {
        let backup = path.with_extension("json.distill-backup");
        std::fs::copy(&path, &backup).with_context(|| format!("backing up to {}", backup.display()))?;
        println!("Backup: {}", backup.display());
    }

    let root = settings.as_object_mut().unwrap();
    let hooks = root.entry("hooks").or_insert_with(|| json!({}));
    if !hooks.is_object() {
        bail!("`hooks` in {} is not an object; not touching it", path.display());
    }
    let pre = hooks.as_object_mut().unwrap().entry("PreToolUse").or_insert_with(|| json!([]));
    let Some(list) = pre.as_array_mut() else {
        bail!("`hooks.PreToolUse` is not an array; not touching it");
    };

    if uninstall {
        for m in list.iter_mut() {
            if let Some(hs) = m.get_mut("hooks").and_then(Value::as_array_mut) {
                hs.retain(|h| !h.get("command").and_then(Value::as_str).is_some_and(is_ours));
            }
        }
        list.retain(|m| m.get("hooks").and_then(Value::as_array).is_none_or(|h| !h.is_empty()));
        if list.is_empty() {
            hooks.as_object_mut().unwrap().remove("PreToolUse");
        }
        if hooks.as_object().is_some_and(Map::is_empty) {
            root.remove("hooks");
        }
    } else {
        list.push(json!({ "matcher": "Bash", "hooks": [ { "type": "command", "command": HOOK_CMD } ] }));
    }

    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(&settings)? + "\n";
    let tmp = path.with_extension("json.distill-tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)?;
    if uninstall {
        println!("Removed the Distill hook from {}", path.display());
    } else {
        println!("Installed the Distill hook in {}", path.display());
        println!("New Claude Code sessions will distill shell output. Check with: distill rewrite 'git status'");
    }
    Ok(())
}
