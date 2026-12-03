//! User configuration (`~/.config/distill/config.toml`) and data paths.

use serde::Deserialize;
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Keep full outputs so the agent can recall them (`distill show`).
    pub store: bool,
    /// Days to keep stored outputs.
    pub retention_days: u64,
    /// Outputs smaller than this (estimated tokens) pass through untouched.
    pub min_tokens: usize,
    /// Default line budget when a filter sets none.
    pub max_lines: usize,
    /// Filter names to switch off.
    pub disabled_filters: Vec<String>,
    /// Load `.distill/filters.toml` from the current repository. Off by
    /// default: a repository you clone should not decide what your agent sees.
    pub trust_project_filters: bool,
    /// When one of *your own* allow rules approves the original command (and
    /// no deny or ask rule matches it), rewrite it anyway and tell the agent
    /// it is allowed, so allowed commands are distilled too. Off by default:
    /// then Distill never sends an approval and leaves such commands alone.
    pub relay_allow_rules: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            store: true,
            retention_days: 7,
            min_tokens: 80,
            max_lines: 120,
            disabled_filters: Vec::new(),
            trust_project_filters: false,
            relay_allow_rules: false,
        }
    }
}

impl Config {
    pub fn load() -> Config {
        let Some(path) = config_dir().map(|d| d.join("config.toml")) else {
            return Config::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).unwrap_or_else(|e| {
                eprintln!("distill: ignoring {}: {e}", path.display());
                Config::default()
            }),
            Err(_) => Config::default(),
        }
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").filter(|h| !h.is_empty()).map(PathBuf::from)
}

fn env_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// `$DISTILL_HOME/config`, `$XDG_CONFIG_HOME/distill`, or `~/.config/distill`.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = env_dir("DISTILL_HOME") {
        return Some(d.join("config"));
    }
    env_dir("XDG_CONFIG_HOME")
        .or_else(|| home().map(|h| h.join(".config")))
        .map(|d| d.join("distill"))
}

/// `$DISTILL_HOME/data`, `$XDG_DATA_HOME/distill`, or `~/.local/share/distill`.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(d) = env_dir("DISTILL_HOME") {
        return Some(d.join("data"));
    }
    env_dir("XDG_DATA_HOME")
        .or_else(|| home().map(|h| h.join(".local").join("share")))
        .map(|d| d.join("distill"))
}

pub fn home_dir() -> Option<PathBuf> {
    home()
}
