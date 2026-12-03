//! Keep each agent's own permission rules in charge.
//!
//! Agents check their allow/ask/deny rules against the command *after* a
//! hook rewrites it. A deny rule for `git push` does not match
//! `distill run -- 'git push'`, so a naive rewrite would turn a refusal into
//! a prompt (or into a run, in bypass modes). An allow rule for `git status`
//! would stop matching too, adding prompts.
//!
//! Distill's answer is simple and strict: work out the verdict the agent's
//! readable rules give the original command and the rewritten one, and only
//! rewrite when they are the same. Since Distill never approves anything
//! itself, the agent then behaves exactly as it would without Distill.
//! If a rules file exists but cannot be read or parsed, nothing is
//! rewritten (fail closed).

use crate::config::home_dir;
use serde_json::Value;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Verdict {
    /// No rule matched: the agent's default (usually "ask").
    Default,
    Allow,
    Ask,
    Deny,
}

#[derive(Debug, Clone)]
enum Matcher {
    /// Claude Code / Cursor / Gemini style: `git push`, `git push:*`,
    /// `npm run *`, `*`.
    Glob(String),
    /// Codex `prefix_rule`: argv prefix, each position a set of alternatives.
    Argv(Vec<Vec<String>>),
    /// VS Code `/regex/` keys.
    Regex(regex::Regex),
}

#[derive(Debug, Default)]
pub struct Rules {
    deny: Vec<Matcher>,
    ask: Vec<Matcher>,
    allow: Vec<Matcher>,
}

/// Rules could not be read safely.
#[derive(Debug)]
pub struct Unreadable(pub PathBuf);

impl Rules {
    pub fn verdict(&self, cmd: &str) -> Verdict {
        // Agents check each `&&` part separately: deny/ask if any part
        // matches, allow only if every part does.
        let parts: Vec<String> = cmd.split("&&").map(normalize).filter(|p| !p.is_empty()).collect();
        let any = |ms: &[Matcher]| parts.iter().any(|p| ms.iter().any(|m| matches(m, p)));
        if any(&self.deny) {
            Verdict::Deny
        } else if any(&self.ask) {
            Verdict::Ask
        } else if !parts.is_empty() && parts.iter().all(|p| self.allow.iter().any(|m| matches(m, p))) {
            Verdict::Allow
        } else {
            Verdict::Default
        }
    }
}

/// True when rewriting `original` to `rewritten` leaves the agent's decision
/// unchanged. Unreadable rules mean "don't rewrite".
pub fn same_verdict(agent: &str, cwd: Option<&Path>, original: &str, rewritten: &str) -> bool {
    check(agent, cwd, original, rewritten).unwrap_or(false)
}

/// What a hook may do with a rewrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Don't rewrite.
    Skip,
    /// Rewrite; the agent decides as it would have on the original.
    Rewrite,
    /// Rewrite and relay the user's own allow rule (opt-in).
    RewriteAllowed,
}

pub fn decide(agent: &str, cwd: Option<&Path>, original: &str, rewritten: &str, relay_allow: bool) -> Decision {
    let Ok(r) = load(agent, cwd) else { return Decision::Skip };
    let (a, b) = (r.verdict(original), r.verdict(rewritten));
    if a == b {
        Decision::Rewrite
    } else if relay_allow && a == Verdict::Allow && b == Verdict::Default {
        Decision::RewriteAllowed
    } else {
        Decision::Skip
    }
}

/// Like [`same_verdict`], but says which file could not be read.
pub fn check(agent: &str, cwd: Option<&Path>, original: &str, rewritten: &str) -> Result<bool, Unreadable> {
    let r = load(agent, cwd)?;
    Ok(r.verdict(original) == r.verdict(rewritten))
}

/// Load the rules an agent applies to shell commands, as far as they live in
/// files Distill can read.
pub fn load(agent: &str, cwd: Option<&Path>) -> Result<Rules, Unreadable> {
    let mut r = Rules::default();
    let home = home_dir();
    let project_dirs = ancestors(cwd, home.as_deref());
    match agent {
        "claude" | "copilot" => {
            // Copilot's PascalCase hook shares Claude Code's schema, and
            // VS Code reads Claude settings files; check both rule sets.
            let mut files = managed_claude_settings();
            let user = std::env::var_os("CLAUDE_CONFIG_DIR")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .or_else(|| home.as_ref().map(|h| h.join(".claude")));
            if let Some(u) = user {
                files.push(u.join("settings.json"));
                files.push(u.join("settings.local.json"));
            }
            for d in &project_dirs {
                files.push(d.join(".claude").join("settings.json"));
                files.push(d.join(".claude").join("settings.local.json"));
            }
            for f in files {
                if let Some(v) = read_json(&f)? {
                    let p = v.get("permissions");
                    add_wrapped(&mut r.deny, p.and_then(|p| p.get("deny")), &["Bash"]);
                    add_wrapped(&mut r.ask, p.and_then(|p| p.get("ask")), &["Bash"]);
                    add_wrapped(&mut r.allow, p.and_then(|p| p.get("allow")), &["Bash"]);
                }
            }
            if agent == "copilot" {
                add_vscode_auto_approve(&mut r, home.as_deref(), &project_dirs)?;
            }
        }
        "codex" => {
            let mut dirs: Vec<PathBuf> = Vec::new();
            if let Some(c) = std::env::var_os("CODEX_HOME").filter(|d| !d.is_empty()) {
                dirs.push(PathBuf::from(c).join("rules"));
            } else if let Some(h) = &home {
                dirs.push(h.join(".codex").join("rules"));
            }
            for d in &project_dirs {
                dirs.push(d.join(".codex").join("rules"));
            }
            for d in dirs {
                let Ok(entries) = std::fs::read_dir(&d) else { continue };
                for e in entries.flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "rules") {
                        let text = std::fs::read_to_string(&p).map_err(|_| Unreadable(p.clone()))?;
                        parse_codex_rules(&text, &mut r).map_err(|_| Unreadable(p.clone()))?;
                    }
                }
            }
        }
        "cursor" => {
            let mut files: Vec<PathBuf> = home.iter().map(|h| h.join(".cursor").join("cli-config.json")).collect();
            for d in &project_dirs {
                files.push(d.join(".cursor").join("cli.json"));
            }
            for f in files {
                if let Some(v) = read_json(&f)? {
                    let p = v.get("permissions");
                    add_wrapped(&mut r.deny, p.and_then(|p| p.get("deny")), &["Shell"]);
                    add_wrapped(&mut r.allow, p.and_then(|p| p.get("allow")), &["Shell"]);
                }
            }
        }
        "gemini" => {
            let mut files: Vec<PathBuf> = home.iter().map(|h| h.join(".gemini").join("settings.json")).collect();
            for d in &project_dirs {
                files.push(d.join(".gemini").join("settings.json"));
            }
            let shells = ["run_shell_command", "ShellTool"];
            for f in files {
                if let Some(v) = read_json(&f)? {
                    let t = v.get("tools");
                    add_wrapped(&mut r.deny, t.and_then(|t| t.get("exclude")), &shells);
                    add_wrapped(&mut r.deny, v.get("excludeTools"), &shells);
                    add_wrapped(&mut r.ask, t.and_then(|t| t.get("confirmationRequired")), &shells);
                    add_wrapped(&mut r.allow, t.and_then(|t| t.get("allowed")), &shells);
                    add_wrapped(&mut r.allow, t.and_then(|t| t.get("core")), &shells);
                    add_wrapped(&mut r.allow, v.get("coreTools"), &shells);
                }
            }
        }
        "droid" => {
            // Droid resolves its home as $FACTORY_HOME_OVERRIDE or $HOME, then `.factory`.
            let base = std::env::var_os("FACTORY_HOME_OVERRIDE").filter(|d| !d.is_empty()).map(PathBuf::from).or(home.clone());
            let mut dirs: Vec<PathBuf> = base.iter().map(|b| b.join(".factory")).collect();
            dirs.extend(project_dirs.iter().map(|d| d.join(".factory")));
            for d in dirs {
                for f in ["settings.json", "settings.local.json"] {
                    if let Some(v) = read_json(&d.join(f))? {
                        let plain = |key: &str| {
                            v.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
                                .map(str::trim).filter(|s| !s.is_empty()).map(|s| Matcher::Glob(s.to_string())).collect::<Vec<_>>()
                        };
                        r.deny.extend(plain("commandDenylist"));
                        r.deny.extend(plain("commandBlocklist"));
                        r.allow.extend(plain("commandAllowlist"));
                    }
                }
            }
        }
        // Trae, Vibe and Antigravity keep no command rules in files Distill
        // can read; their own checks run on the rewritten command.
        _ => {}
    }
    Ok(r)
}

fn managed_claude_settings() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if cfg!(target_os = "macos") {
        v.push(PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json"));
    } else if cfg!(unix) {
        v.push(PathBuf::from("/etc/claude-code/managed-settings.json"));
    }
    v
}

/// `cwd` and its parents up to (not including) the home directory, which
/// holds the user-level files already read.
fn ancestors(cwd: Option<&Path>, home: Option<&Path>) -> Vec<PathBuf> {
    let start = cwd.map(Path::to_path_buf).or_else(|| std::env::current_dir().ok());
    let mut out = Vec::new();
    let mut cur = start;
    while let Some(d) = cur {
        if Some(d.as_path()) == home {
            break;
        }
        out.push(d.clone());
        cur = d.parent().map(Path::to_path_buf);
    }
    out
}

/// Missing or empty: `None`. Present but unreadable or invalid: error.
fn read_json(path: &Path) -> Result<Option<Value>, Unreadable> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let t = text.trim_start_matches('\u{feff}').trim();
            if t.is_empty() {
                return Ok(None);
            }
            serde_json::from_str(t)
                .or_else(|_| serde_json::from_str(&strip_jsonc(t)))
                .map(Some)
                .map_err(|_| Unreadable(path.to_path_buf()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Unreadable(path.to_path_buf())),
    }
}

/// `Tool(pattern)` entries for any of `tools`; a bare tool name means "all
/// commands".
fn add_wrapped(out: &mut Vec<Matcher>, list: Option<&Value>, tools: &[&str]) {
    for s in list.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
        let s = s.trim();
        for t in tools {
            if s == *t {
                out.push(Matcher::Glob("*".into()));
            } else if let Some(inner) = s.strip_prefix(t).and_then(|r| r.strip_prefix('(')).and_then(|r| r.strip_suffix(')')) {
                out.push(Matcher::Glob(inner.trim().to_string()));
            }
        }
    }
}

/// VS Code `chat.tools.terminal.autoApprove`: keys are command prefixes or
/// `/regex/`; `true` approves, `false` forces a prompt.
fn add_vscode_auto_approve(r: &mut Rules, home: Option<&Path>, project_dirs: &[PathBuf]) -> Result<(), Unreadable> {
    let mut files = Vec::new();
    if let Some(h) = home {
        for app in ["Code", "Code - Insiders", "VSCodium", "Cursor"] {
            if cfg!(target_os = "macos") {
                files.push(h.join("Library/Application Support").join(app).join("User/settings.json"));
            } else {
                files.push(h.join(".config").join(app).join("User/settings.json"));
            }
        }
    }
    for d in project_dirs {
        files.push(d.join(".vscode").join("settings.json"));
    }
    for f in files {
        let Some(v) = read_json(&f)? else { continue };
        let Some(map) = v.get("chat.tools.terminal.autoApprove").and_then(Value::as_object) else { continue };
        for (k, val) in map {
            let m = if k.len() > 2 && k.starts_with('/') && k.ends_with('/') {
                match regex::Regex::new(&k[1..k.len() - 1]) {
                    Ok(re) => Matcher::Regex(re),
                    Err(_) => return Err(Unreadable(f.clone())),
                }
            } else {
                Matcher::Glob(k.clone())
            };
            match val.as_bool() {
                Some(true) => r.allow.push(m),
                // `false` or an object with options: treat as "must ask".
                _ => r.ask.push(m),
            }
        }
    }
    Ok(())
}

/// Parse the `prefix_rule(pattern=[...], decision="...")` calls in a Codex
/// `.rules` file. Anything else in the file is ignored; a `prefix_rule` we
/// can't parse is an error.
fn parse_codex_rules(text: &str, r: &mut Rules) -> Result<(), ()> {
    let mut rest = text;
    while let Some(i) = rest.find("prefix_rule(") {
        let after = &rest[i + "prefix_rule(".len()..];
        let end = matching_paren(after).ok_or(())?;
        let call = &after[..end];
        rest = &after[end..];
        let pattern = call.find("pattern").ok_or(())?;
        let lb = call[pattern..].find('[').ok_or(())? + pattern;
        let rb = matching_bracket(&call[lb..]).ok_or(())? + lb;
        let list: Value = serde_json::from_str(&call[lb..=rb].replace('\'', "\"")).map_err(|_| ())?;
        let argv: Vec<Vec<String>> = list
            .as_array()
            .ok_or(())?
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(vec![s.clone()]),
                Value::Array(a) => a.iter().map(|x| x.as_str().map(str::to_string).ok_or(())).collect(),
                _ => Err(()),
            })
            .collect::<Result<_, _>>()?;
        let decision = call
            .split("decision")
            .nth(1)
            .and_then(|d| d.split(['"', '\'']).nth(1))
            .unwrap_or("allow");
        let m = Matcher::Argv(argv);
        match decision {
            "forbidden" => r.deny.push(m),
            "prompt" => r.ask.push(m),
            _ => r.allow.push(m),
        }
    }
    Ok(())
}

fn matching_paren(s: &str) -> Option<usize> {
    matching(s, '(', ')', 1)
}

fn matching_bracket(s: &str) -> Option<usize> {
    matching(&s[1..], '[', ']', 1).map(|i| i + 1)
}

/// Index of the closer that brings `depth` to zero, skipping quoted text.
fn matching(s: &str, open: char, close: char, mut depth: i32) -> Option<usize> {
    let mut quote: Option<char> = None;
    for (i, c) in s.char_indices() {
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == open => depth += 1,
            None if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            None => {}
        }
    }
    None
}

/// Collapse whitespace and drop leading `VAR=value` assignments.
fn normalize(cmd: &str) -> String {
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let start = words
        .iter()
        .position(|w| !(w.contains('=') && w.split('=').next().is_some_and(|k| !k.is_empty() && k.chars().all(|c| c == '_' || c.is_ascii_alphanumeric()))))
        .unwrap_or(words.len());
    words[start..].join(" ")
}

fn matches(m: &Matcher, cmd: &str) -> bool {
    match m {
        Matcher::Glob(p) => glob(cmd, p),
        Matcher::Regex(re) => re.is_match(cmd),
        Matcher::Argv(argv) => {
            let words: Vec<String> = crate::shell::analyze(cmd)
                .map(|a| a.words)
                .unwrap_or_else(|| cmd.split_whitespace().map(str::to_string).collect());
            argv.len() <= words.len() && argv.iter().zip(&words).all(|(alts, w)| alts.iter().any(|a| a == w))
        }
    }
}

/// Claude-style command patterns. `:*` means "followed by anything";
/// a trailing ` *` also matches the bare prefix; `*` elsewhere matches any
/// text; no wildcard means the exact command or that command plus arguments.
fn glob(cmd: &str, pattern: &str) -> bool {
    let p = normalize(&pattern.replace(":*", " *"));
    if p.is_empty() || p.chars().all(|c| c == '*' || c == ' ') {
        return true;
    }
    if !p.contains('*') {
        return cmd == p || cmd.starts_with(&format!("{p} "));
    }
    if let Some(prefix) = p.strip_suffix(" *") {
        if !prefix.contains('*') {
            return cmd == prefix || cmd.starts_with(&format!("{prefix} "));
        }
        if glob_re(prefix).is_match(cmd) {
            return true;
        }
    }
    glob_re(&p).is_match(cmd)
}

fn glob_re(p: &str) -> regex::Regex {
    let body: Vec<String> = p.split('*').map(regex::escape).collect();
    regex::Regex::new(&format!("^{}$", body.join(".*"))).expect("escaped glob is a valid regex")
}

/// Remove `//` and `/* */` comments and trailing commas (VS Code JSONC).
fn strip_jsonc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    let mut in_str = false;
    while let Some(c) = chars.next() {
        if in_str {
            out.push(c);
            if c == '\\' {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_str = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut prev = ' ';
                for n in chars.by_ref() {
                    if prev == '*' && n == '/' {
                        break;
                    }
                    prev = n;
                }
            }
            _ => out.push(c),
        }
    }
    // Trailing commas before } or ].
    let re = regex::Regex::new(r",(\s*[}\]])").unwrap();
    re.replace_all(&out, "$1").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(deny: &[&str], ask: &[&str], allow: &[&str]) -> Rules {
        let g = |v: &[&str]| v.iter().map(|s| Matcher::Glob(s.to_string())).collect();
        Rules { deny: g(deny), ask: g(ask), allow: g(allow) }
    }

    const RW: &str = "distill run -- 'git push origin main'";

    #[test]
    fn glob_forms() {
        assert!(glob("git push origin", "git push:*"));
        assert!(glob("git push", "git push:*"));
        assert!(!glob("git pushx", "git push:*"));
        assert!(glob("npm run build", "npm run *"));
        assert!(glob("git -C /x diff --stat", "git -C * diff *"));
        assert!(glob("anything at all", "*"));
        assert!(glob("ls -la", "ls"));
        assert!(!glob("lsof", "ls"));
    }

    #[test]
    fn deny_rule_blocks_the_rewrite() {
        let r = rules(&["git push:*"], &[], &[]);
        assert_eq!(r.verdict("git push origin main"), Verdict::Deny);
        assert_eq!(r.verdict(RW), Verdict::Default);
        assert_ne!(r.verdict("git push origin main"), r.verdict(RW), "rewriting would weaken the deny");
    }

    #[test]
    fn allow_rule_blocks_the_rewrite_and_distill_allow_cannot_escalate() {
        let r = rules(&[], &[], &["git push:*"]);
        assert_ne!(r.verdict("git push origin main"), r.verdict(RW), "rewriting would add a prompt");
        let r = rules(&[], &[], &["distill:*"]);
        assert_ne!(r.verdict("git push origin main"), r.verdict(RW), "rewriting would auto-approve");
        let r = rules(&[], &[], &["*"]);
        assert_eq!(r.verdict("git push origin main"), r.verdict(RW), "blanket rules stay the same");
    }

    #[test]
    fn relay_only_for_the_users_own_allow() {
        let r = rules(&[], &[], &["git push:*"]);
        let (a, b) = (r.verdict("git push origin main"), r.verdict(RW));
        assert_eq!((a, b), (Verdict::Allow, Verdict::Default));
        let r = rules(&[], &["git push --force:*"], &["git push:*"]);
        assert_eq!(r.verdict("git push --force"), Verdict::Ask, "ask beats allow: never relayed");
    }

    #[test]
    fn compound_and_env_prefixes() {
        let r = rules(&["git push:*"], &[], &["cd *"]);
        assert_eq!(r.verdict("cd app && git push"), Verdict::Deny);
        assert_eq!(r.verdict("GIT_TRACE=1 git push"), Verdict::Deny);
        let r = rules(&[], &[], &["cd *", "git status"]);
        assert_eq!(r.verdict("cd app && git status"), Verdict::Allow);
        assert_eq!(r.verdict("cd app && git log"), Verdict::Default);
    }

    #[test]
    fn codex_prefix_rules() {
        let mut r = Rules::default();
        parse_codex_rules(
            r#"
# comment
prefix_rule(pattern=["git", ["push", "fetch"]], decision="forbidden")
prefix_rule(
    pattern = ['aws', '--version'],
    decision = "allow",
    justification = "read-only (no side effects)",
)
"#,
            &mut r,
        )
        .unwrap();
        assert_eq!(r.verdict("git push origin"), Verdict::Deny);
        assert_eq!(r.verdict("git fetch"), Verdict::Deny);
        assert_eq!(r.verdict("git status"), Verdict::Default);
        assert_eq!(r.verdict("aws --version"), Verdict::Allow);
        assert!(parse_codex_rules("prefix_rule(pattern=[git push])", &mut Rules::default()).is_err());
    }

    #[test]
    fn wrapped_entries_and_jsonc() {
        let mut v = Vec::new();
        add_wrapped(&mut v, Some(&serde_json::json!(["Bash(git push:*)", "Read(./x)", "Bash"])), &["Bash"]);
        assert_eq!(v.len(), 2);
        let j = strip_jsonc("{\n // c\n \"a\": [\"x // not a comment\",], /* b */\n}");
        let v: Value = serde_json::from_str(&j).unwrap();
        assert_eq!(v["a"][0], "x // not a comment");
    }

    #[test]
    fn droid_lists() {
        let d = std::env::temp_dir().join(format!("distill-droid-{}", std::process::id()));
        std::fs::create_dir_all(d.join(".factory")).unwrap();
        std::fs::write(d.join(".factory/settings.json"), r#"{"commandDenylist":["git push"],"commandAllowlist":["git status"]}"#).unwrap();
        let r = load("droid", Some(&d)).unwrap();
        assert_eq!(r.verdict("git push origin"), Verdict::Deny);
        assert_eq!(r.verdict("git status"), Verdict::Allow);
        assert!(!same_verdict("droid", Some(&d), "git status", "distill run -- 'git status'"));
        assert!(same_verdict("droid", Some(&d), "cargo test", "distill run -- 'cargo test'"));
        std::fs::remove_dir_all(&d).ok();
    }

    #[test]
    fn unreadable_settings_fail_closed() {
        let d = std::env::temp_dir().join(format!("distill-perm-{}", std::process::id()));
        std::fs::create_dir_all(d.join(".claude")).unwrap();
        std::fs::write(d.join(".claude/settings.json"), "{ not json").unwrap();
        assert!(load("claude", Some(&d)).is_err());
        assert!(!same_verdict("claude", Some(&d), "git status", "distill run -- 'git status'"));
        let _ = std::fs::remove_dir_all(&d);
    }
}
