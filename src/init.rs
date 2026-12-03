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
    /// Droid's `hooks.json` keeps the event map at the root, not under `hooks`.
    events_at_root: bool,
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
            events_at_root: false,
            note: "New Claude Code sessions will distill shell output.",
        },
        "codex" => Target {
            agent: "codex",
            path: env_dir("CODEX_HOME").map_or_else(|| home().map(|h| h.join(".codex")), Ok)?.join("hooks.json"),
            event: "PreToolUse",
            matcher: Some("Bash"),
            flat_extra: json!({}),
            root_defaults: json!({}),
            events_at_root: false,
            note: "New Codex sessions will distill shell output. Codex still asks for approval as usual.",
        },
        "gemini" => Target {
            agent: "gemini",
            path: home()?.join(".gemini").join("settings.json"),
            event: "BeforeTool",
            matcher: Some("run_shell_command"),
            flat_extra: json!({}),
            root_defaults: json!({}),
            events_at_root: false,
            note: "Experimental: Gemini CLI will ask you to confirm each rewritten command.",
        },
        "cursor" => Target {
            agent: "cursor",
            path: home()?.join(".cursor").join("hooks.json"),
            event: "preToolUse",
            matcher: None,
            flat_extra: json!({ "matcher": "Shell" }),
            root_defaults: json!({ "version": 1 }),
            events_at_root: false,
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
            events_at_root: false,
            note: "Experimental: installed for this repository only (VS Code Copilot Chat and Copilot CLI).",
        },
        "droid" => {
            let dir = env_dir("FACTORY_HOME_OVERRIDE").map_or_else(home, Ok)?.join(".factory");
            let (path, events_at_root) = droid_hook_file(&dir);
            Target {
                agent: "droid",
                path,
                event: "PreToolUse",
                matcher: Some("Execute"),
                flat_extra: json!({}),
                root_defaults: json!({}),
                events_at_root,
                note: "Experimental: new Droid sessions will distill shell output.",
            }
        }
        "trae" => Target {
            agent: "trae",
            path: home()?.join(".trae").join("hooks.json"),
            event: "PreToolUse",
            matcher: Some("RunCommand"),
            flat_extra: json!({}),
            root_defaults: json!({ "version": 1 }),
            events_at_root: false,
            note: "Experimental: new Trae sessions will distill shell output.",
        },
        other => bail!("unknown agent {other:?}"),
    })
}

/// The file whose `PreToolUse` hooks Droid actually runs. Droid merges root
/// `hooks.json` over the `hooks` key of `settings.json` per event, so adding
/// `PreToolUse` to `hooks.json` would shadow hooks already live in settings.
fn droid_hook_file(dir: &std::path::Path) -> (PathBuf, bool) {
    let read = |p: PathBuf| std::fs::read_to_string(p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    let has = |v: Option<Value>, ptr: &str| v.and_then(|v| v.pointer(ptr).and_then(Value::as_array).map(|a| !a.is_empty())).unwrap_or(false);
    let hooks_json = dir.join("hooks.json");
    if !has(read(hooks_json.clone()), "/PreToolUse") && has(read(dir.join("settings.json")), "/hooks/PreToolUse") {
        return (dir.join("settings.json"), false);
    }
    (hooks_json, true)
}

fn events_ptr(t: &Target) -> String {
    if t.events_at_root { format!("/{}", t.event) } else { format!("/hooks/{}", t.event) }
}

fn hook_cmd(agent: &str) -> String {
    format!("distill hook {agent}")
}

fn is_ours(cmd: &str, agent: &str) -> bool {
    cmd.trim_start_matches(['\'', '"']).contains("distill") && cmd.contains(&format!("hook {agent}"))
}

/// Every hook command registered under the target's event.
fn hook_commands(root: &Value, t: &Target) -> Vec<String> {
    let list = root.pointer(&events_ptr(t)).and_then(Value::as_array).cloned().unwrap_or_default();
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
    match agent {
        "vibe" => return Ok(format!("# {}\n{}", vibe_path()?.display(), vibe_entry())),
        "antigravity" => {
            let d = antigravity_dir()?;
            return Ok(format!("// {}\n{}\n// {}\n{}", d.join("plugin.json").display(), ANTIGRAVITY_PLUGIN, d.join("hooks.json").display(), antigravity_hooks()));
        }
        _ => {}
    }
    let t = target(agent)?;
    let mut root = t.root_defaults.clone();
    if t.events_at_root {
        root.as_object_mut().unwrap().insert(t.event.into(), json!([entry(&t)]));
    } else {
        root.as_object_mut().unwrap().insert("hooks".into(), json!({ t.event: [entry(&t)] }));
    }
    Ok(format!("// {}\n{}", t.path.display(), serde_json::to_string_pretty(&root)?))
}

pub fn install(agent: &str, uninstall: bool, force: bool) -> Result<()> {
    match agent {
        "vibe" => return install_vibe(uninstall, force),
        "antigravity" => return install_antigravity(uninstall, force),
        _ => {}
    }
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
    let hooks = if t.events_at_root { &mut root } else { obj.entry("hooks").or_insert_with(|| json!({})) };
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
        if !t.events_at_root && root.pointer("/hooks").and_then(Value::as_object).is_some_and(Map::is_empty) {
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

// ---- Mistral Vibe: `[[hooks]]` tables in ~/.vibe/hooks.toml ----

const VIBE_NAME: &str = "distill-rewrite";

fn vibe_path() -> Result<PathBuf> {
    Ok(env_dir("VIBE_HOME").map_or_else(|| home_dir().context("HOME is unset").map(|h| h.join(".vibe")), Ok)?.join("hooks.toml"))
}

fn vibe_entry() -> String {
    format!(
        "[[hooks]]\nname = \"{VIBE_NAME}\"\ntype = \"pre_tool\"\nmatch = \"bash\"\ncommand = \"{}\"\ntimeout = 10.0\nstrict = false\n",
        hook_cmd("vibe")
    )
}

/// Split a TOML file into the text before the first `[[hooks]]` and one
/// chunk per `[[hooks]]` table (each chunk runs up to the next table header).
fn vibe_chunks(text: &str) -> (String, Vec<String>) {
    let mut head = String::new();
    let mut chunks: Vec<String> = Vec::new();
    for line in text.split_inclusive('\n') {
        let t = line.trim();
        if t == "[[hooks]]" {
            chunks.push(String::new());
        } else if t.starts_with('[') && !chunks.is_empty() {
            // Another table ends the hook list; keep it as its own chunk.
            chunks.push(String::new());
        }
        match chunks.last_mut() {
            Some(c) => c.push_str(line),
            None => head.push_str(line),
        }
    }
    (head, chunks)
}

fn vibe_is_ours(chunk: &str) -> bool {
    chunk.trim_start().starts_with("[[hooks]]") && chunk.contains(&format!("name = \"{VIBE_NAME}\""))
}

fn install_vibe(uninstall: bool, force: bool) -> Result<()> {
    let path = vibe_path()?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    toml::from_str::<toml::Value>(&text).with_context(|| format!("{} is not valid TOML; not touching it", path.display()))?;
    let (head, chunks) = vibe_chunks(&text);
    let installed = chunks.iter().any(|c| vibe_is_ours(c));
    let new = if uninstall {
        if !installed {
            println!("Distill hook is not installed in {}", path.display());
            return Ok(());
        }
        let kept: String = chunks.into_iter().filter(|c| !vibe_is_ours(c)).collect();
        head + &kept
    } else {
        if installed {
            println!("Distill hook is already installed in {}", path.display());
            return Ok(());
        }
        if text.contains("rtk hook") && !force {
            bail!("another command-rewriting hook (RTK) is installed in {}. Remove it first (`rtk init --uninstall`), or pass --force.", path.display());
        }
        let mut t = text.clone();
        if !t.is_empty() && !t.ends_with('\n') {
            t.push('\n');
        }
        if !t.is_empty() {
            t.push('\n');
        }
        t + &vibe_entry()
    };
    toml::from_str::<toml::Value>(&new).context("internal error: edited hooks.toml would not parse")?;
    write_with_backup(&path, &new, "toml")?;
    report(uninstall, &path, "Experimental: new Vibe sessions will distill shell output.");
    Ok(())
}

// ---- Google Antigravity: a plugin under ~/.gemini/config/plugins/distill ----

const ANTIGRAVITY_PLUGIN: &str = r#"{
  "name": "distill",
  "version": "1.0.0",
  "description": "Compress shell output for the agent; errors are always kept."
}
"#;

fn antigravity_dir() -> Result<PathBuf> {
    Ok(home_dir().context("HOME is unset")?.join(".gemini/config/plugins/distill"))
}

fn antigravity_hooks() -> String {
    let v = json!({ "distill-rewrite": { "enabled": true, "PreToolUse": [
        { "matcher": "run_command", "hooks": [ { "type": "command", "command": hook_cmd("antigravity"), "timeout": 10 } ] }
    ] } });
    serde_json::to_string_pretty(&v).unwrap() + "\n"
}

fn install_antigravity(uninstall: bool, _force: bool) -> Result<()> {
    let dir = antigravity_dir()?;
    let (plugin, hooks) = (dir.join("plugin.json"), dir.join("hooks.json"));
    let ours = std::fs::read_to_string(&plugin).is_ok_and(|t| t.contains("\"name\": \"distill\""));
    if uninstall {
        if !ours {
            println!("Distill plugin is not installed in {}", dir.display());
            return Ok(());
        }
        for f in [&plugin, &hooks] {
            if f.exists() {
                std::fs::remove_file(f)?;
            }
        }
        let _ = std::fs::remove_dir(&dir); // only if now empty
        println!("Removed the Distill plugin from {}", dir.display());
        return Ok(());
    }
    if ours {
        println!("Distill plugin is already installed in {}", dir.display());
        return Ok(());
    }
    if dir.exists() && std::fs::read_dir(&dir)?.next().is_some() {
        bail!("{} exists and is not Distill's plugin; not touching it", dir.display());
    }
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&plugin, ANTIGRAVITY_PLUGIN)?;
    std::fs::write(&hooks, antigravity_hooks())?;
    report(false, &dir, "Experimental: restart Antigravity to load the plugin.");
    Ok(())
}

fn write_with_backup(path: &std::path::Path, text: &str, ext: &str) -> Result<()> {
    if path.exists() {
        let backup = path.with_extension(format!("{ext}.distill-backup"));
        std::fs::copy(path, &backup).with_context(|| format!("backing up to {}", backup.display()))?;
        println!("Backup: {}", backup.display());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension(format!("{ext}.distill-tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

fn report(uninstall: bool, path: &std::path::Path, note: &str) {
    if uninstall {
        println!("Removed the Distill hook from {}", path.display());
    } else {
        println!("Installed the Distill hook in {}", path.display());
        println!("{note} Check with: distill rewrite 'git status'");
    }
}
