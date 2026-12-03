//! `distill run`: execute a command, distill its output, keep the original.

use crate::config::Config;
use crate::engine::{render, Compiled};
use crate::filters::{FilterSpec, Registry};
use crate::store::{self, Record};
use crate::tokens::estimate;
use anyhow::Result;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::Instant;

/// Outputs larger than this are stored and filtered only up to this size.
const MAX_CAPTURE: usize = 64 * 1024 * 1024;

pub struct Distilled {
    pub text: String,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub raw_lines: usize,
    pub out_lines: usize,
    pub id: Option<String>,
    /// False when Distill decided to pass the raw output through.
    pub changed: bool,
}

/// Distill `raw` with `spec`. When `save` is set and the result is worth it,
/// the raw output is stored so the agent can recall it.
pub fn distill(cfg: &Config, spec: &FilterSpec, raw_bytes: &[u8], exit: i32, save: bool) -> Result<Distilled> {
    let raw = String::from_utf8_lossy(raw_bytes);
    let raw_tokens = estimate(&raw);
    let raw_lines = raw.lines().count();
    let passthrough = |raw_tokens| Distilled {
        text: raw.to_string(),
        raw_tokens,
        out_tokens: raw_tokens,
        raw_lines,
        out_lines: raw_lines,
        id: None,
        changed: false,
    };
    if raw_tokens < cfg.min_tokens {
        return Ok(passthrough(raw_tokens));
    }
    let compiled = Compiled::new(spec)?;
    let lines = compiled.apply(cfg, &raw, exit);
    let preview = render(&lines, Some("000000"));
    let out_tokens = estimate(&preview);
    // Not worth a footer and a stored file for a small gain.
    if out_tokens * 10 >= raw_tokens * 9 {
        return Ok(passthrough(raw_tokens));
    }
    let id = if save && cfg.store { store::save(raw_bytes).ok() } else { None };
    let mut text = render(&lines, id.as_deref());
    let pct = 100 - (out_tokens * 100 / raw_tokens.max(1));
    match &id {
        Some(id) => text.push_str(&format!(
            "[distill: ~{raw_tokens} → ~{out_tokens} tokens (-{pct}%) · full output: distill show {id}]\n"
        )),
        None => text.push_str(&format!("[distill: ~{raw_tokens} → ~{out_tokens} tokens (-{pct}%)]\n")),
    }
    Ok(Distilled { out_lines: lines.len(), text, raw_tokens, out_tokens, raw_lines, id, changed: true })
}

/// Run `cmd` through `/bin/sh`, merging stderr into stdout (the agent sees
/// them combined anyway), then print the distilled result. Returns the
/// command's exit code.
pub fn run(reg: &Registry, cfg: &Config, cmd: &str, filter: Option<&str>) -> i32 {
    let analysis = crate::shell::analyze(cmd);
    let spec = match filter {
        Some(name) => reg.get(name),
        None => analysis.as_ref().and_then(|a| reg.find(a)),
    }
    .or_else(|| reg.get("generic"));

    let started = Instant::now();
    let script = format!("{{ {cmd}\n}} 2>&1");
    let child = Command::new("/bin/sh")
        .arg("-c")
        .arg(&script)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .env("DISTILL_ACTIVE", "1")
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("distill: cannot start /bin/sh: {e}");
            return 127;
        }
    };

    let mut raw = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match out.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if raw.len() < MAX_CAPTURE {
                        raw.extend_from_slice(&buf[..n.min(MAX_CAPTURE - raw.len())]);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
    let code = match child.wait() {
        Ok(status) => exit_code(status),
        Err(_) => 1,
    };
    let cmd_ms = started.elapsed().as_millis() as u64;

    let t = Instant::now();
    // A bug in a filter must never cost the user their output: catch panics
    // and fall back to the raw bytes.
    let result = spec.map(|s| {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| distill(cfg, s, &raw, code, true)))
            .unwrap_or_else(|_| Err(anyhow::anyhow!("internal error")));
        (s, r)
    });
    let mut stdout = std::io::stdout().lock();
    match result {
        Some((s, Ok(d))) => {
            let _ = stdout.write_all(d.text.as_bytes());
            let _ = stdout.flush();
            if d.changed {
                store::maybe_prune(cfg);
            }
            let _ = store::append(&Record {
                ts: store::now(),
                id: d.id,
                filter: s.name.clone(),
                project: store::project_name(),
                cmd: crate::filters::command_label(s, analysis.as_ref()),
                exit: code,
                raw_tokens: d.raw_tokens,
                out_tokens: d.out_tokens,
                raw_lines: d.raw_lines,
                out_lines: d.out_lines,
                overhead_us: t.elapsed().as_micros() as u64,
                cmd_ms,
            });
        }
        other => {
            // Never lose output because of a Distill problem.
            let _ = stdout.write_all(&raw);
            let _ = stdout.flush();
            if let Some((s, Err(e))) = other {
                eprintln!("distill: filter `{}` failed ({e:#}); showing raw output", s.name);
            }
        }
    }
    code
}

#[cfg(unix)]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(1))
}

#[cfg(not(unix))]
fn exit_code(status: std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
}
