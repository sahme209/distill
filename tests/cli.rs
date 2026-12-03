//! End-to-end tests against the built binary, with an isolated DISTILL_HOME.

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

fn home(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("distill-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn distill(home: &PathBuf, args: &[&str], stdin: Option<&str>) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_distill"))
        .args(args)
        .env("DISTILL_HOME", home)
        .env_remove("DISTILL_DISABLE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    if let Some(s) = stdin {
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    }
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

fn text(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

#[test]
fn hook_rewrites_known_commands_and_keeps_other_fields() {
    let h = home("hook");
    let ev = r#"{"tool_name":"Bash","tool_input":{"command":"git status","description":"Show status","timeout":5000}}"#;
    let o = distill(&h, &["hook", "claude"], Some(ev));
    assert!(o.status.success());
    let v: serde_json::Value = serde_json::from_slice(&o.stdout).expect("hook prints JSON");
    let input = &v["hookSpecificOutput"]["updatedInput"];
    assert!(input["command"].as_str().unwrap().ends_with("run -- 'git status'"), "{input}");
    assert_eq!(input["description"], "Show status");
    assert_eq!(input["timeout"], 5000);
    assert!(v["hookSpecificOutput"].get("permissionDecision").is_none(), "hook must never approve commands");
}

#[test]
fn hook_is_silent_for_everything_else() {
    let h = home("hook-silent");
    for ev in [
        r#"{"tool_name":"Bash","tool_input":{"command":"git status | head -5"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"echo hi"}}"#,
        r#"{"tool_name":"Bash","tool_input":{"command":"git status --porcelain"}}"#,
        r#"{"tool_name":"Read","tool_input":{"file_path":"/etc/hosts"}}"#,
        r#"not json"#,
    ] {
        let o = distill(&h, &["hook", "claude"], Some(ev));
        assert!(o.status.success());
        assert!(o.stdout.is_empty(), "expected no rewrite for {ev}: {}", text(&o));
    }
}

#[test]
fn run_preserves_exit_code_and_recall_is_lossless() {
    let h = home("run");
    // 300 noisy lines with one error in the middle; command fails with 3.
    let script = "i=0; while [ $i -lt 300 ]; do i=$((i+1)); if [ $i = 150 ]; then echo 'error: disk full on /dev/sda1' >&2; else echo \"processing item $i of the batch\"; fi; done; exit 3";
    let o = distill(&h, &["run", "--filter", "generic", "--", script], None);
    assert_eq!(o.status.code(), Some(3), "exit code must pass through");
    let out = text(&o);
    assert!(out.contains("error: disk full on /dev/sda1"), "error line kept (stderr merged): {out}");
    assert!(out.lines().count() < 150, "output was distilled");
    let id = out
        .rsplit("distill show ")
        .next()
        .and_then(|s| s.split(']').next())
        .expect("footer has an id")
        .trim()
        .to_string();

    let full = distill(&h, &["show", &id], None);
    assert_eq!(text(&full).lines().count(), 300, "show returns every line");

    let slice = distill(&h, &["show", &id, "--lines", "149-151"], None);
    let s = text(&slice);
    assert_eq!(s.lines().count(), 3);
    assert!(s.contains("   150  error: disk full"), "{s}");

    let gain = distill(&h, &["gain"], None);
    assert!(text(&gain).contains("tokens saved"), "{}", text(&gain));
}

#[test]
fn small_output_passes_through_untouched() {
    let h = home("small");
    let o = distill(&h, &["run", "--", "printf 'a\\nb\\n'"], None);
    assert_eq!(text(&o), "a\nb\n");
    assert!(o.status.success());
}

#[test]
fn benchmark_fixtures_keep_every_error_line() {
    let h = home("bench");
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures");
    let o = distill(&h, &["bench", fixtures], None);
    let table = text(&o);
    assert_eq!(o.status.code(), Some(0), "a protected line went missing:\n{table}");
    let total = table.lines().find(|l| l.contains("**Total**")).unwrap();
    let pct: f64 = total.rsplit("**").nth(3).unwrap().trim_end_matches('%').parse().unwrap();
    assert!(pct >= 50.0, "overall savings regressed to {pct}%:\n{table}");
}

#[test]
fn init_patches_and_unpatches_settings() {
    let h = home("init");
    let claude = h.join("claude");
    std::fs::create_dir_all(&claude).unwrap();
    let settings = claude.join("settings.json");
    std::fs::write(&settings, r#"{"theme":"dark","hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"rtk hook claude"}]}]}}"#).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_distill"))
            .args(args)
            .env("DISTILL_HOME", &h)
            .env("CLAUDE_CONFIG_DIR", &claude)
            .output()
            .unwrap()
    };
    let o = run(&["init", "claude"]);
    assert!(!o.status.success(), "refuses to stack on top of RTK");

    std::fs::write(&settings, r#"{"theme":"dark"}"#).unwrap();
    assert!(run(&["init", "claude"]).status.success());
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v["theme"], "dark");
    assert_eq!(v["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "distill hook claude");

    assert!(run(&["init", "claude", "--uninstall"]).status.success());
    let v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&settings).unwrap()).unwrap();
    assert_eq!(v, serde_json::json!({"theme": "dark"}));
}

#[test]
fn stored_data_is_private_and_logs_no_arguments() {
    let h = home("privacy");
    // A search whose argument could be sensitive (e.g. a member's name).
    let script = "grep -rn 'Jane Q Member' /dev/null";
    let _ = distill(&h, &["run", "--", script], None);
    let noisy = "i=0; while [ $i -lt 300 ]; do i=$((i+1)); echo \"row $i for Jane Q Member\"; done";
    let _ = distill(&h, &["run", "--filter", "generic", "--", noisy], None);

    let stats = std::fs::read_to_string(h.join("data/stats.jsonl")).unwrap();
    assert!(!stats.contains("Jane"), "stats must not contain command arguments: {stats}");
    assert!(stats.contains("\"cmd\":\"grep\""), "{stats}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: PathBuf| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(h.join("data")), 0o700);
        assert_eq!(mode(h.join("data/stats.jsonl")), 0o600);
        for e in std::fs::read_dir(h.join("data/store")).unwrap() {
            assert_eq!(mode(e.unwrap().path()), 0o600, "stored outputs are owner-only");
        }
    }
}

#[test]
fn init_installs_and_removes_for_every_agent() {
    let h = home("agents");
    let fake_home = h.join("home");
    let repo = h.join("repo");
    std::fs::create_dir_all(&fake_home).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    // Existing user content in Gemini's settings must survive both ways.
    std::fs::create_dir_all(fake_home.join(".gemini")).unwrap();
    std::fs::write(fake_home.join(".gemini/settings.json"), r#"{"theme":"Dracula"}"#).unwrap();

    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_distill"))
            .args(args)
            .current_dir(&repo)
            .env("HOME", &fake_home)
            .env("DISTILL_HOME", &h)
            .env("CLAUDE_CONFIG_DIR", fake_home.join(".claude"))
            .env("CODEX_HOME", fake_home.join(".codex"))
            .output()
            .unwrap()
    };
    let read = |p: PathBuf| -> serde_json::Value { serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap() };

    // Existing Vibe hooks and Droid settings hooks must survive too.
    std::fs::create_dir_all(fake_home.join(".vibe")).unwrap();
    std::fs::write(fake_home.join(".vibe/hooks.toml"), "[[hooks]]\nname = \"mine\"\ntype = \"pre_tool\"\nmatch = \"*\"\ncommand = \"true\"\n").unwrap();
    let all = ["claude", "codex", "gemini", "cursor", "copilot", "droid", "trae", "vibe", "antigravity"];
    for agent in all {
        let o = run(&["init", agent]);
        assert!(o.status.success(), "{agent}: {}", String::from_utf8_lossy(&o.stderr));
    }
    assert_eq!(read(fake_home.join(".codex/hooks.json"))["hooks"]["PreToolUse"][0]["hooks"][0]["command"], "distill hook codex");
    let g = read(fake_home.join(".gemini/settings.json"));
    assert_eq!(g["theme"], "Dracula");
    assert_eq!(g["hooks"]["BeforeTool"][0]["matcher"], "run_shell_command");
    let c = read(fake_home.join(".cursor/hooks.json"));
    assert_eq!(c["version"], 1);
    assert_eq!(c["hooks"]["preToolUse"][0]["command"], "distill hook cursor");
    assert_eq!(read(repo.join(".github/hooks/distill.json"))["hooks"]["PreToolUse"][0]["command"], "distill hook copilot");
    let d = read(fake_home.join(".factory/hooks.json"));
    assert_eq!(d["PreToolUse"][0]["matcher"], "Execute");
    assert_eq!(d["PreToolUse"][0]["hooks"][0]["command"], "distill hook droid");
    let t = read(fake_home.join(".trae/hooks.json"));
    assert_eq!((t["version"].clone(), t["hooks"]["PreToolUse"][0]["matcher"].clone()), (1.into(), "RunCommand".into()));
    let v: toml::Value = toml::from_str(&std::fs::read_to_string(fake_home.join(".vibe/hooks.toml")).unwrap()).unwrap();
    assert_eq!(v["hooks"].as_array().unwrap().len(), 2);
    assert_eq!(v["hooks"][1]["command"].as_str(), Some("distill hook vibe"));
    let a = read(fake_home.join(".gemini/config/plugins/distill/hooks.json"));
    assert_eq!(a["distill-rewrite"]["PreToolUse"][0]["matcher"], "run_command");

    // Second install is a no-op, not a duplicate.
    assert!(run(&["init", "codex"]).status.success());
    assert_eq!(read(fake_home.join(".codex/hooks.json"))["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);

    for agent in all {
        assert!(run(&["init", agent, "--uninstall"]).status.success(), "{agent}");
    }
    let v: toml::Value = toml::from_str(&std::fs::read_to_string(fake_home.join(".vibe/hooks.toml")).unwrap()).unwrap();
    assert_eq!(v["hooks"].as_array().unwrap().len(), 1, "the user's own Vibe hook stays");
    assert!(!fake_home.join(".gemini/config/plugins/distill").exists());
    assert_eq!(read(fake_home.join(".factory/hooks.json")), serde_json::json!({}));
    assert_eq!(read(fake_home.join(".gemini/settings.json")), serde_json::json!({"theme": "Dracula"}));
    assert_eq!(read(fake_home.join(".codex/hooks.json")), serde_json::json!({}));
    assert!(!repo.join(".github/hooks/distill.json").exists(), "copilot file Distill created is removed");
}

#[test]
fn every_agent_hook_answers_its_own_protocol() {
    let h = home("protocols");
    let cases = [
        ("codex", r#"{"hook_event_name":"PreToolUse","permission_mode":"default","tool_name":"Bash","tool_input":{"command":"git status"}}"#, "/hookSpecificOutput/updatedInput/command"),
        ("copilot", r#"{"tool_name":"bash","tool_input":{"command":"git status"}}"#, "/hookSpecificOutput/updatedInput/command"),
        ("cursor", r#"{"tool_input":{"command":"git status"}}"#, "/updated_input/command"),
        ("gemini", r#"{"tool_name":"run_shell_command","tool_input":{"command":"git status"}}"#, "/hookSpecificOutput/tool_input/command"),
        ("droid", r#"{"tool_name":"Execute","tool_input":{"command":"git status"}}"#, "/hookSpecificOutput/updatedInput/command"),
        ("trae", r#"{"tool_name":"RunCommand","tool_input":{"command":"git status"}}"#, "/hookSpecificOutput/updatedInput/command"),
        ("vibe", r#"{"tool_name":"bash","tool_input":{"command":"git status"}}"#, "/hook_specific_output/tool_input/command"),
        ("antigravity", r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"git status"}}}"#, "/overwrite/CommandLine"),
    ];
    for (agent, ev, ptr) in cases {
        let o = distill(&h, &["hook", agent], Some(ev));
        let v: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|_| panic!("{agent}: {}", text(&o)));
        let cmd = v.pointer(ptr).and_then(|c| c.as_str()).unwrap_or_else(|| panic!("{agent}: {v}"));
        assert!(cmd.ends_with("run -- 'git status'"), "{agent}: {cmd}");
    }
    // Cursor always gets a JSON object back, even when nothing changes.
    assert_eq!(text(&distill(&h, &["hook", "cursor"], Some(r#"{"tool_input":{"command":"echo hi"}}"#))).trim(), "{}");
    let pass = text(&distill(&h, &["hook", "antigravity"], Some(r#"{"toolCall":{"name":"run_command","args":{"CommandLine":"echo hi"}}}"#)));
    assert_eq!(pass.trim(), r#"{"decision":"allow"}"#);
}
