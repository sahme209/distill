//! Lossless recall: full outputs on disk, plus a savings log.
//!
//! Layout under the data directory (mode 0700):
//!   store/<id>.log    raw output of one command, kept `retention_days`
//!   stats.jsonl       one JSON record per distilled command
//!   .last_prune       timestamp marker for retention cleanup

use crate::config::{data_dir, Config};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Record {
    /// Unix seconds.
    pub ts: u64,
    pub id: Option<String>,
    pub filter: String,
    pub project: String,
    /// Which command it was (`"git log"`, `"pytest"`), without arguments.
    pub cmd: String,
    pub exit: i32,
    pub raw_tokens: usize,
    pub out_tokens: usize,
    pub raw_lines: usize,
    pub out_lines: usize,
    /// Time spent inside Distill itself (filtering + storage), microseconds.
    pub overhead_us: u64,
    /// Wall time of the wrapped command, milliseconds.
    pub cmd_ms: u64,
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn root() -> Result<PathBuf> {
    let dir = data_dir().context("cannot find a data directory (HOME is unset)")?;
    create_private_dir(&dir)?;
    Ok(dir)
}

fn create_private_dir(dir: &PathBuf) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// New files are readable by the owner only (0600).
fn private_file(opts: &mut fs::OpenOptions) -> &mut fs::OpenOptions {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts
}

fn store_dir() -> Result<PathBuf> {
    let d = root()?.join("store");
    create_private_dir(&d)?;
    Ok(d)
}

fn new_id() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    // splitmix64 over time and pid: short, well-spread ids.
    let mut x = (nanos as u64) ^ ((std::process::id() as u64) << 32);
    x = x.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^= x >> 31;
    format!("{:06x}", x & 0xff_ffff)
}

/// Save raw output; returns its id.
pub fn save(raw: &[u8]) -> Result<String> {
    let dir = store_dir()?;
    for _ in 0..8 {
        let id = new_id();
        let path = dir.join(format!("{id}.log"));
        if path.exists() {
            continue;
        }
        let mut f = private_file(fs::OpenOptions::new().write(true).create_new(true)).open(&path)?;
        f.write_all(raw)?;
        return Ok(id);
    }
    bail!("could not allocate a store id")
}

pub fn load(id: &str) -> Result<String> {
    if id.is_empty() || !id.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("invalid id {id:?}");
    }
    let path = store_dir()?.join(format!("{id}.log"));
    let bytes = fs::read(&path).with_context(|| format!("no stored output {id} (expired or never saved)"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn append(rec: &Record) -> Result<()> {
    let path = root()?.join("stats.jsonl");
    let mut f = private_file(fs::OpenOptions::new().create(true).append(true)).open(path)?;
    let mut line = serde_json::to_string(rec)?;
    line.push('\n');
    f.write_all(line.as_bytes())?;
    Ok(())
}

pub fn records(since: u64) -> Result<Vec<Record>> {
    let path = root()?.join("stats.jsonl");
    let Ok(text) = fs::read_to_string(path) else { return Ok(Vec::new()) };
    Ok(text
        .lines()
        .filter_map(|l| serde_json::from_str::<Record>(l).ok())
        .filter(|r| r.ts >= since)
        .collect())
}

/// Delete stored outputs past retention. Runs at most every 6 hours.
pub fn maybe_prune(cfg: &Config) {
    let Ok(root) = root() else { return };
    let marker = root.join(".last_prune");
    let fresh = fs::metadata(&marker)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age < Duration::from_secs(6 * 3600));
    if fresh {
        return;
    }
    let _ = fs::write(&marker, now().to_string());
    prune_stats(&root.join("stats.jsonl"), 90);
    let Ok(dir) = store_dir() else { return };
    let max_age = Duration::from_secs(cfg.retention_days * 86_400);
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let old = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age > max_age);
            if old {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

/// Keep only the last `days` of savings records.
fn prune_stats(path: &std::path::Path, days: u64) {
    let Ok(text) = fs::read_to_string(path) else { return };
    let cutoff = now().saturating_sub(days * 86_400);
    let kept: String = text
        .lines()
        .filter(|l| serde_json::from_str::<Record>(l).is_ok_and(|r| r.ts >= cutoff))
        .map(|l| format!("{l}\n"))
        .collect();
    if kept.len() != text.len() {
        let tmp = path.with_extension("jsonl.tmp");
        if private_file(fs::OpenOptions::new().write(true).create(true).truncate(true))
            .open(&tmp)
            .and_then(|mut f| f.write_all(kept.as_bytes()))
            .is_ok()
        {
            let _ = fs::rename(&tmp, path);
        }
    }
}

/// Name of the current project: the git root's folder name, else the cwd's.
pub fn project_name() -> String {
    let Ok(cwd) = std::env::current_dir() else { return "?".into() };
    let mut dir = cwd.clone();
    loop {
        if dir.join(".git").exists() {
            break;
        }
        if !dir.pop() {
            dir = cwd;
            break;
        }
    }
    dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "/".into())
}
